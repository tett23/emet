use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;

use emet::json::{JsonValue, parse_json};
use emet::testing::{
    AfterScope, DependencyType, TestConfig, TestEffectClass, TestOutputFormat, TestTree,
    run_test_tree,
};

struct Project(PathBuf);

impl Project {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("emet-adr0047-{}-{label}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, source: &str) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, source).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_emet"))
            .current_dir(&self.0)
            .arg("test")
            .args(args)
            .output()
            .unwrap()
    }

    fn format(&self, path: &str, format: &str, seed: &str) -> Output {
        self.run(&[
            path,
            "--format",
            format,
            "--seed",
            seed,
            "--no-history",
            "-j",
            "1",
        ])
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn decoded(output: &str) -> Vec<JsonValue> {
    assert!(output.ends_with('\n'));
    output
        .lines()
        .map(|line| parse_json(line).unwrap())
        .collect()
}

fn field<'a>(row: &'a JsonValue, key: &str) -> &'a str {
    row.get(key).and_then(JsonValue::as_str).unwrap()
}

#[test]
fn adr0047_i1_formats() {
    let project = Project::new("formats");
    let file = "examples/tests/Double.emet";
    let original = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(file)).unwrap();
    project.write(file, &original.replace("4 (double 2)", "5 (double 2)"));

    let ai = project.format(file, "ai", "7");
    assert_eq!(
        ai.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&ai.stderr)
    );
    assert!(ai.stderr.is_empty());
    let source_line = original
        .lines()
        .position(|line| line.contains("assertEqual \"pair\""))
        .unwrap();
    let column = original
        .lines()
        .nth(source_line)
        .unwrap()
        .find("assertEqual")
        .unwrap()
        + 1;
    assert_eq!(
        String::from_utf8(ai.stdout).unwrap(),
        format!(
            "{{\"id\":\"double/pair\",\"status\":\"fail\",\"at\":[\"{file}\",{},{}],\"expected\":\"5\",\"actual\":\"4\"}}\n{{\"v\":1,\"seed\":\"7\",\"jobs\":1,\"pass\":1,\"fail\":1,\"timeout\":0,\"skip\":0}}\n",
            source_line + 1,
            column
        )
    );
    let human = project.format(file, "human", "7");
    assert_eq!(human.status.code(), Some(1));
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.contains("[PASS] double/zero"));
    assert!(human.contains("pair: expected 5, got 4"));
    let json = project.format(file, "json", "7");
    assert_eq!(json.status.code(), Some(1));
    let json = parse_json(std::str::from_utf8(&json.stdout).unwrap()).unwrap();
    assert_eq!(json.get("passed").unwrap().as_u64(), Some(1));
    assert_eq!(json.get("failed").unwrap().as_u64(), Some(1));

    for args in [
        vec![file, "--format", "ai", "--list"],
        vec![file, "--list", "--format", "ai"],
        vec!["timings", "--format", "ai"],
    ] {
        let invalid = project.run(&args);
        assert_eq!(invalid.status.code(), Some(2));
        assert!(invalid.stdout.is_empty());
    }

    project.write(file, &original);
    for format in ["ai", "human", "json"] {
        let success = project.format(file, format, "7");
        assert_eq!(success.status.code(), Some(0));
        if format == "ai" {
            let bytes = std::str::from_utf8(&success.stdout).unwrap();
            assert_eq!(
                bytes,
                "{\"v\":1,\"seed\":\"7\",\"jobs\":1,\"pass\":2,\"fail\":0,\"timeout\":0,\"skip\":0}\n"
            );
        }
    }
    project.write(
        "Host.emet",
        r#"
import std::Test::Spec

console :: Unit -> <Console> Unit
console () = perform Console.print "console output"

process :: Unit -> <Process> Unit
process () = case perform Process.run "echo" ["process output"] of { _ -> () }

tests :: TestTree
tests = describe "host" [itHost "console" console, itHost "process" process]
"#,
    );
    let quiet = project.run(&[
        "Host.emet",
        "--format",
        "ai",
        "--no-history",
        "--profile-json",
    ]);
    assert_eq!(
        quiet.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    let rows = decoded(std::str::from_utf8(&quiet.stdout).unwrap());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("pass").unwrap().as_u64(), Some(2));
    assert!(parse_json(std::str::from_utf8(&quiet.stderr).unwrap()).is_ok());

    project.write(file, "invalid =\n");
    let invalid = project.format(file, "ai", "7");
    assert_ne!(invalid.status.code(), Some(0));
    assert!(invalid.stdout.is_empty());
    assert!(String::from_utf8_lossy(&invalid.stderr).contains("error["));
}

#[test]
fn adr0047_i2_order() {
    let ai = TestOutputFormat::parse("ai").unwrap();
    let config = TestConfig {
        format: ai,
        no_history: true,
        seed: 7,
        jobs: 3,
        timeout_ms: Some(200),
        ..Default::default()
    };
    let effect = TestEffectClass::PureDeterministic;
    let run = |order: [u64; 2]| {
        let tree = TestTree::group(
            "suite",
            vec![
                TestTree::single_test("first", effect, move |_| {
                    thread::sleep(Duration::from_millis(order[0]));
                    Err("one".into())
                }),
                TestTree::single_test("slow", effect, |ctx| {
                    while !ctx.is_cancelled() {
                        thread::sleep(Duration::from_millis(1));
                    }
                    Ok(())
                }),
                TestTree::single_test("last", effect, move |_| {
                    thread::sleep(Duration::from_millis(order[1]));
                    Err("two".into())
                }),
                TestTree::after(
                    DependencyType::AllSucceed,
                    AfterScope::Pattern("first".into()),
                    TestTree::single_test("dependent", effect, |_| Ok(())),
                ),
            ],
        );
        let report = run_test_tree(&tree, &config).unwrap();
        assert_eq!(report.exit_code(), 1);
        report.render(ai)
    };
    let one = run([1, 30]);
    let two = run([30, 1]);
    assert_eq!(one, two);
    let rows = decoded(&one);
    assert_eq!(rows.len(), 4);
    assert_eq!(field(&rows[0], "id"), "suite/first");
    assert_eq!(field(&rows[1], "id"), "suite/slow");
    assert_eq!(field(&rows[1], "status"), "timeout");
    assert_eq!(field(&rows[2], "id"), "suite/last");
    assert_eq!(rows[3].get("skip").unwrap().as_u64(), Some(1));
    assert_eq!(rows[3].get("fail").unwrap().as_u64(), Some(2));
    assert_eq!(rows[3].get("timeout").unwrap().as_u64(), Some(1));

    let project = Project::new("empty");
    let empty = project.run(&["--format", "ai", "--seed", "7", "--no-history", "-j", "3"]);
    assert_eq!(empty.status.code(), Some(0));
    assert_eq!(
        empty.stdout,
        b"{\"v\":1,\"seed\":\"7\",\"jobs\":3,\"pass\":0,\"fail\":0,\"timeout\":0,\"skip\":0}\n"
    );

    let project = Project::new("timeout-site");
    let source = r#"import std::Test::Spec
slow :: Unit -> <Time> Unit
slow () = perform Time.sleepMs 500
tests :: TestTree
tests = describe "nested" [itHost "slow" slow]
"#;
    project.write("Timeout.emet", source);
    let config = TestConfig {
        timeout_ms: Some(20),
        ..config
    };
    let timeout = emet::testing::run_emet_tests(&[project.0.join("Timeout.emet")], &config);
    assert_eq!(timeout.exit_code, 1, "{}", timeout.stderr);
    let rows = decoded(&timeout.stdout);
    assert_eq!(field(&rows[0], "status"), "timeout");
    assert_eq!(field(&rows[0], "id"), "nested/slow");
    let line = source.lines().nth(4).unwrap();
    let site = rows[0].get("at").and_then(JsonValue::as_array).unwrap();
    assert_eq!(site[0].as_str(), Some("Timeout.emet"));
    assert_eq!(site[1].as_u64(), Some(5));
    assert_eq!(
        site[2].as_u64(),
        Some(line.find("itHost").unwrap() as u64 + 1)
    );

    let duplicate_ids = Project::new("duplicate-ids");
    duplicate_ids.write(
        "Duplicates.emet",
        r#"import std::Test::Spec
import std::Test::Assert
first :: Unit -> <Fail> Unit
first () = assertEqual "first" 1 4
second :: Unit -> <Fail> Unit
second () = assertEqual "second" 2 4
third :: Unit -> <Fail> Unit
third () = assertEqual "third" 3 4
tests :: TestTree
tests = describe "group" [it "tag" first, it "tag" second, it "tag#2" third]
"#,
    );
    let duplicate_ids = duplicate_ids.run(&[
        "Duplicates.emet",
        "--format",
        "ai",
        "--no-history",
        "-j",
        "3",
    ]);
    assert_eq!(duplicate_ids.status.code(), Some(1));
    let rows = decoded(std::str::from_utf8(&duplicate_ids.stdout).unwrap());
    assert_eq!(rows.len(), 4);
    assert_eq!(field(&rows[1], "id"), field(&rows[2], "id"));
    assert_eq!(field(&rows[1], "expected"), "2");
    assert_eq!(field(&rows[2], "expected"), "3");
}

#[test]
fn adr0047_i3_utf8() {
    let ai = TestOutputFormat::parse("ai").unwrap();
    let prefix = format!("line\n\"{}", "x".repeat(249));
    assert_eq!(prefix.len(), 255);
    let inputs = [prefix.clone(), format!("{prefix}a"), format!("{prefix}漢")];
    let tests = inputs
        .iter()
        .enumerate()
        .map(|(i, value)| {
            let value = value.clone();
            TestTree::single_test(
                i.to_string(),
                TestEffectClass::PureDeterministic,
                move |_| Err(value.clone()),
            )
        })
        .collect();
    let config = TestConfig {
        format: ai,
        no_history: true,
        jobs: 1,
        ..Default::default()
    };
    let rendered = run_test_tree(&TestTree::group("cases", tests), &config)
        .unwrap()
        .render(ai);
    let rows = decoded(&rendered);
    assert_eq!(rows.len(), inputs.len() + 1);
    assert_eq!(field(&rows[0], "message"), inputs[0]);
    assert_eq!(field(&rows[1], "message"), inputs[1]);
    assert!(rows[0].get("cut").is_none());
    assert!(rows[1].get("cut").is_none());
    assert_eq!(field(&rows[2], "message"), prefix);
    let cut = rows[2].get("cut").and_then(JsonValue::as_array).unwrap();
    assert_eq!(cut, [JsonValue::String("message".into())]);

    let project = Project::new("utf8-values");
    let expected = format!("{}漢", "x".repeat(254));
    let actual = format!("{}字", "x".repeat(254));
    project.write(
        "Values.emet",
        &format!(
            "import std::Test::Spec\nimport std::Test::Assert\n\
        check :: Unit -> <Fail> Unit\ncheck () = assertEqual \"value\" {expected:?} {actual:?}\n\
        tests :: TestTree\ntests = it \"values\" check\n"
        ),
    );
    let output = project.format("Values.emet", "ai", "7");
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = decoded(std::str::from_utf8(&output.stdout).unwrap());
    let prefix = format!("\"{}", "x".repeat(254));
    assert_eq!(field(&rows[0], "expected"), prefix);
    assert_eq!(field(&rows[0], "actual"), prefix);
    assert!(rows[0].get("message").is_none());
    let cut = rows[0].get("cut").and_then(JsonValue::as_array).unwrap();
    assert_eq!(
        cut,
        [
            JsonValue::String("expected".into()),
            JsonValue::String("actual".into())
        ]
    );
}

#[test]
fn adr0047_a1_replay() {
    let project = Project::new("replay");
    let passing = (0..100)
        .map(|i| format!("it \"ok-{i}\" pass, "))
        .collect::<String>();
    project.write("Replay.emet", &format!(
        "import std::Test::Spec\nimport std::Test::Prop\nimport std::Test::Assert\n\
        pass :: Unit -> <Fail> Unit\npass () = assertBool \"pass\" True\n\
        reject :: Int -> <Fail, Rand, Trace> Unit\nreject i = assertEqual \"property\" (-1) i\n\
        tests :: TestTree\ntests = describe \"replay\" [{passing}prop \"fails\" (int (linear 1 10)) reject]\n"
    ));
    let seed = "18446744073709551615";
    let ai = project.format("Replay.emet", "ai", seed);
    let human = project.format("Replay.emet", "human", seed);
    let json = project.format("Replay.emet", "json", seed);
    for run in [&ai, &human, &json] {
        assert_eq!(
            run.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
    assert!(ai.stdout.len() < human.stdout.len());
    assert!(ai.stdout.len() < json.stdout.len());
    let rows = decoded(std::str::from_utf8(&ai.stdout).unwrap());
    assert_eq!(rows.len(), 2);
    assert_eq!(field(&rows[0], "id"), "replay/fails");
    assert!(!field(&rows[0], "counterexample").is_empty());
    assert_eq!(field(&rows[1], "seed"), seed);
    assert_eq!(rows[1].get("pass").unwrap().as_u64(), Some(100));
    let replay = project.format("Replay.emet", "ai", field(&rows[1], "seed"));
    assert_eq!(ai.stdout, replay.stdout);
    let human = String::from_utf8(human.stdout).unwrap();
    assert!(human.contains(&format!("minimal: {}", field(&rows[0], "counterexample"))));
}

#[test]
fn adr0047_i1_public_api_literals() {
    use std::sync::Arc;

    use emet::eval::FrozenVal;
    use emet::testing::{FlattenedTest, TestCaseResult, TestOutcomeKind, TestReport};

    let body = Arc::new(|_: &emet::testing::TestContext| Err("legacy body".to_owned()));
    let tree = TestTree::SingleTest {
        name: "legacy".to_owned(),
        effect_class: TestEffectClass::PureDeterministic,
        body: body.clone(),
    };
    let TestTree::SingleTest {
        name,
        effect_class,
        body,
    } = tree
    else {
        unreachable!();
    };
    let leaf = FlattenedTest {
        tree_index: 0,
        test_id: name,
        effect_class,
        deps: Vec::new(),
        resource_scopes: Vec::new(),
        body,
    };
    let report = TestReport {
        seed: 1,
        jobs: 1,
        results: vec![TestCaseResult {
            tree_index: leaf.tree_index,
            test_id: leaf.test_id,
            outcome: TestOutcomeKind::Fail,
            duration_us: 0,
            estimated_us: 0,
            message: Some("legacy body".to_owned()),
        }],
    };
    assert_eq!(report.exit_code(), 1);

    let frozen = FrozenVal::Data {
        type_name: "Maybe".to_owned(),
        ctor_name: "Just".to_owned(),
        type_module: None,
        fields: vec![FrozenVal::Unit].into(),
        field_names: None,
    };
    let FrozenVal::Data {
        type_name,
        ctor_name,
        type_module,
        fields,
        field_names,
    } = frozen
    else {
        unreachable!();
    };
    assert_eq!(type_name, "Maybe");
    assert_eq!(ctor_name, "Just");
    assert!(type_module.is_none() && field_names.is_none());
    assert!(matches!(fields.as_slice(), [FrozenVal::Unit]));
}
