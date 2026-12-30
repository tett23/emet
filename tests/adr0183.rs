//! Emet ADR 0183: the evaluator needs fewer instructions, and gives the same responses, the
//! same diagnostics, and the same numbers of steps as before.

use std::collections::BTreeMap;
use std::sync::Arc;

use emet::cbor::{encode_cbor, parse_cbor};
use emet::embed::{EmbedEngine, HostCallContext, HostFunctionSpec, HostModuleSpec, LoadedProgram};
use emet::eval::{EvalConfig, Value};
use emet::ffi::{
    EmetBytes, EmetProgram, emet_buffer_free, emet_call_cbor, emet_engine_free, emet_engine_new,
    emet_load_memory_project, emet_program_free,
};
use emet::json::JsonValue;
use emet::numeric::BigInt;

const MANIFEST: &str = "[package]\nname = \"adr0183\"\nversion = \"0.1.0\"\nedition = \"2024\"\n";

const SOURCE: &str = "\
import std::Foldable
import Host

data Shape = Dot | Box Int Int

data Id a = Id a

instance Foldable Id where {
  foldMap g (Id x) = g x
}

one :: Int
one = 1

size :: Shape -> Int
size Dot = 0
size (Box a b)
  | a == b = a
  | otherwise = a * b + 1

go :: Int -> Int -> Int
go n acc = n <= 1 ? acc : go (n - 1) (acc * n + (n - 2) * (n + 3))

pub loop :: Int
loop = go 6 1

pub shapes :: List Int
shapes = [size Dot, size (Box 2 3), size (Box (1 + 1) 2)]

pub unused :: Int
unused = loop == 0 ? never : kept + kept
  where {
    kept = 3 * 4
    never = div 1 0
  }

pub failing :: Int
failing = 1 + (2 * (3 + div one (go 1 0)))

pub sixteen :: Int -> Int
sixteen x = x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+x)))))))))))))))

pub seventeen :: Int -> Int
seventeen x = x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+(x+x))))))))))))))))

nats :: Int -> List Int
nats n = n : lazy (nats (n + 1))

tk :: Int -> List Int -> List Int
tk 0 _ = []
tk n [] = []
tk n (x : r) = x : tk (n - 1) r

pub equalLazy :: Bool
equalLazy = (1 : lazy [2, 3]) == [1, 2, 3]

pub endless :: Bool
endless = nats 0 == nats 0

pub lazyFailing :: Bool
lazyFailing = (1 : lazy [div 1 0]) == [1, 2]

pub stream :: List Int
stream = tk 4 (nats 3)

total :: Foldable t => t Int -> Int
total xs = foldr (\\x acc -> x + acc) one xs

other :: Foldable t => t Int -> Int
other xs = foldr (\\x acc -> x * acc) one xs

pub lacking :: Int
lacking = total (Id one)

pub lackingToo :: Int
lackingToo = other (Id one)

pub nested :: Int
nested = Host.again 0 + loop
";

fn files() -> BTreeMap<String, String> {
    BTreeMap::from([
        ("emet.toml".to_owned(), MANIFEST.to_owned()),
        ("src/main.emet".to_owned(), SOURCE.to_owned()),
    ])
}

/// A project whose host function `again` calls `loop` of the same project.
fn load() -> LoadedProgram {
    let mut engine = EmbedEngine::new();
    engine.register_host_module(HostModuleSpec {
        module_name: "Host".to_owned(),
        functions: vec![HostFunctionSpec {
            name: "again".to_owned(),
            signature: "Int -> Int".to_owned(),
            arity: 1,
            required_effect: None,
            callback: Arc::new(|ctx: &mut HostCallContext<'_>, _: &[Value]| {
                ctx.call_function("loop", vec![])
                    .map(|result| result.value)
                    .map_err(|bag| Box::new(bag.resolve().remove(0)))
            }),
        }],
        ..HostModuleSpec::default()
    });
    engine
        .load_memory_project(&files())
        .unwrap_or_else(|bag| panic!("{:#?}", bag.resolve()))
}

/// The value and the statistics of a call, or its whole diagnostics.
fn call(program: &LoadedProgram, name: &str, step_limit: u64) -> String {
    let args = match name {
        "sixteen" | "seventeen" => vec![Value::Int(BigInt::from_i64(1))],
        _ => vec![],
    };
    let config = EvalConfig {
        step_limit,
        ..EvalConfig::default()
    };
    match program.call_function_with_config(name, args, &config) {
        Ok(outcome) => format!("{outcome:?}"),
        Err(bag) => format!("{:?}", bag.resolve()),
    }
}

/// The functions that [`call`] calls. `endless` stops at every limit.
const NAMES: &[&str] = &[
    "loop",
    "shapes",
    "unused",
    "failing",
    "sixteen",
    "seventeen",
    "equalLazy",
    "endless",
    "lazyFailing",
    "stream",
    "lacking",
    "lackingToo",
    "nested",
];

const LIMIT: u64 = 100_000;

/// The outcomes that 9a51fd4, whose evaluator is that of 03351bf, gives at every step limit before
/// this ADR. A line
/// has the name of the function, the first and the last limit, and their outcome.
const RECORDED: &str = include_str!("fixtures/adr0183/outcomes.tsv");

fn recorded() -> impl Iterator<Item = (&'static str, u64, u64, &'static str)> {
    RECORDED.lines().map(|line| {
        let mut parts = line.splitn(4, '\t');
        let mut part = || parts.next().expect("four parts");
        let (name, first, last) = (part(), part(), part());
        let limit = |text: &str| text.parse().expect("a limit");
        (name, limit(first), limit(last), part())
    })
}

/// Every step limit from 0 to more than the steps that a function needs gives the value, the
/// statistics, or the whole diagnostic of the recorded version.
#[test]
fn adr0183_i1_i2_i3_every_step_limit_gives_the_recorded_outcome() {
    let program = load();
    let mut seen = Vec::new();
    for (name, first, last, outcome) in recorded() {
        for limit in first..=last {
            assert_eq!(
                call(&program, name, limit),
                outcome,
                "{name}, limit {limit}"
            );
        }
        if !seen.contains(&name) {
            seen.push(name);
        }
    }
    assert_eq!(seen, NAMES);
}

/// Any two calls of one project after one another give what they give in projects of their own,
/// also when the first one ends with a diagnostic or at the step limit.
#[test]
fn adr0183_i5_a_call_does_not_change_the_next_one() {
    let first_calls: BTreeMap<&str, String> = NAMES
        .iter()
        .map(|name| (*name, call(&load(), name, LIMIT)))
        .collect();
    let program = load();
    for before in NAMES {
        for limit in [LIMIT, 20] {
            for name in NAMES {
                let _ = call(&program, before, limit);
                assert_eq!(
                    call(&program, name, LIMIT),
                    first_calls[name],
                    "{name} after {before} with the limit {limit}"
                );
            }
        }
    }
}

#[test]
fn adr0183_i5_calls_on_several_threads_give_the_outcomes_of_single_calls() {
    let first_calls: Vec<String> = NAMES
        .iter()
        .map(|name| call(&load(), name, LIMIT))
        .collect();
    let program = load();
    std::thread::scope(|scope| {
        for thread in 0..4 {
            let (program, first_calls) = (&program, &first_calls);
            scope.spawn(move || {
                for turn in 0..3 * NAMES.len() {
                    let at = (thread + turn) % NAMES.len();
                    let given = call(program, NAMES[at], LIMIT);
                    assert_eq!(given, first_calls[at], "{}", NAMES[at]);
                }
            });
        }
    });
    // One thread after another, so that each call takes the program of the call before.
    for name in ["equalLazy", "endless", "lazyFailing", "stream"] {
        for _ in 0..2 {
            let given = std::thread::scope(|scope| {
                scope
                    .spawn(|| call(&program, name, LIMIT))
                    .join()
                    .expect("the thread of the call")
            });
            let at = NAMES.iter().position(|known| *known == name).expect(name);
            assert_eq!(given, first_calls[at], "{name}");
        }
    }
}

/// The bytes of the response of `name` over the C ABI, for a list of `depth` lists.
fn respond(program: *const EmetProgram, name: &str, depth: usize) -> (i32, Vec<u8>) {
    let arg = (0..depth).fold(JsonValue::Null, |inner, _| JsonValue::Array(vec![inner]));
    let request = encode_cbor(&JsonValue::Object(vec![
        ("fn".into(), JsonValue::String(name.into())),
        ("args".into(), JsonValue::Array(vec![arg])),
    ]))
    .expect("encode the request");
    let mut response = EmetBytes::empty();
    // SAFETY: the pointers are valid for the call, and the response is freed once.
    unsafe {
        let rc = emet_call_cbor(program, request.as_ptr(), request.len(), &mut response);
        let bytes = if response.ptr.is_null() {
            vec![]
        } else {
            std::slice::from_raw_parts(response.ptr, response.len).to_vec()
        };
        emet_buffer_free(response);
        (rc, bytes)
    }
}

/// The response adds one level to a value, so a value of 255 lists reaches the limit of 256.
#[test]
fn adr0183_i1_i4_a_response_that_is_too_deep_is_empty() {
    let files = JsonValue::Object(
        files()
            .into_iter()
            .filter(|(path, _)| path != "src/main.emet")
            .chain([(
                "src/main.emet".to_owned(),
                "pub once :: a -> List a\nonce x = [x]\n\n\
                 pub twice :: a -> List (List a)\ntwice x = [[x]]\n"
                    .to_owned(),
            )])
            .map(|(path, text)| (path, JsonValue::String(text)))
            .collect(),
    );
    let files = encode_cbor(&files).expect("encode the files");
    let engine = emet_engine_new();
    let mut program: *mut EmetProgram = std::ptr::null_mut();
    let mut diagnostics = EmetBytes::empty();
    // SAFETY: the pointers are valid for the call.
    let rc = unsafe {
        emet_load_memory_project(
            engine,
            files.as_ptr(),
            files.len(),
            &mut program,
            &mut diagnostics,
        )
    };
    assert_eq!(rc, 0);

    let (rc, bytes) = respond(program, "once", 254);
    assert_eq!(rc, 0);
    let response = parse_cbor(&bytes).expect("decode the response");
    // The bytes are those that the encoder of JSON values writes.
    assert_eq!(encode_cbor(&response).expect("encode the response"), bytes);
    assert_eq!(respond(program, "twice", 254), (0, vec![]));

    // SAFETY: each is freed once, and none is used after.
    unsafe {
        emet_buffer_free(diagnostics);
        emet_program_free(program);
        emet_engine_free(engine);
    }
}

/// Writes the outcomes of [`RECORDED`]. It ran once, on 9a51fd4.
#[test]
#[ignore = "records the outcomes of the version that it runs on"]
fn adr0183_record_the_outcomes() {
    let program = load();
    for name in NAMES {
        let mut first = 0;
        let mut outcome = call(&program, name, 0);
        for limit in 1..=700 {
            let next = call(&program, name, limit);
            if next != outcome {
                println!("{name}\t{first}\t{}\t{outcome}", limit - 1);
                (first, outcome) = (limit, next);
            }
        }
        println!("{name}\t{first}\t700\t{outcome}");
    }
}
