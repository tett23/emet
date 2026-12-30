//! Runs the calls that a host recorded with `EMET_RECORD` again, and compares the results.
//!
//! `emet-replay [--times N] [--write FILE] RECORD...` prints the machine instructions of the
//! loads and of the calls, and the counts of `EMET_IR_COUNTS` and `EMET_IR_PHASES`.
//! `--write` keeps the responses, so that two builds of Emet can be compared.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::Mutex;

use emet::ffi::{self, EmetBytes, EmetEngine, EmetProgram};
use emet::ir_counts::machine_instructions;

type Sources = HashMap<Vec<u8>, (i32, Vec<u8>)>;
type HostAnswer = (Vec<Vec<u8>>, i32);

struct Event {
    tag: u8,
    thread: u64,
    object: u64,
    status: i32,
    parts: Vec<Vec<u8>>,
}

static SOURCES: Mutex<Option<Sources>> = Mutex::new(None);
static ANSWERS: Mutex<VecDeque<HostAnswer>> = Mutex::new(VecDeque::new());

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }

    fn number(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }

    fn event(&mut self) -> Option<Event> {
        let tag = *self.take(1)?.first()?;
        let thread = self.number()?;
        let object = self.number()?;
        let status = self.number()? as i64 as i32;
        let parts = (0..self.number()?)
            .map(|_| {
                let len = self.number()? as usize;
                self.take(len).map(<[u8]>::to_vec)
            })
            .collect::<Option<_>>()?;
        Some(Event {
            tag,
            thread,
            object,
            status,
            parts,
        })
    }
}

unsafe extern "C" fn parse(
    _user: *mut c_void,
    source: *const u8,
    len: usize,
    out: *mut *mut u8,
    out_len: *mut usize,
) -> i32 {
    let source = if len == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(source, len) }
    };
    let sources = SOURCES.lock().expect("sources");
    let Some((status, tree)) = sources.as_ref().and_then(|map| map.get(source)) else {
        eprintln!("no recorded tree for a source of {len} bytes");
        return 2;
    };
    let copy = tree.clone().into_boxed_slice();
    unsafe {
        *out_len = copy.len();
        *out = Box::into_raw(copy).cast();
    }
    *status
}

unsafe extern "C" fn free(_user: *mut c_void, ptr: *mut u8, len: usize) {
    drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(ptr, len)) });
}

unsafe extern "C" fn host(
    _user: *mut c_void,
    effect: *const u8,
    effect_len: usize,
    op: *const u8,
    op_len: usize,
    args: *const u8,
    args_len: usize,
    out: *mut EmetBytes,
) -> i32 {
    let asked = [(effect, effect_len), (op, op_len), (args, args_len)]
        .map(|(ptr, len)| unsafe { std::slice::from_raw_parts(ptr, len) });
    let answer = ANSWERS.lock().expect("answers").pop_front();
    let Some((parts, status)) = answer else {
        eprintln!("one more host call than in the record");
        return 1;
    };
    if asked != [&parts[0][..], &parts[1], &parts[2]] {
        eprintln!("another host call than in the record");
        return 1;
    }
    unsafe { *out = ffi::emet_bytes_new(parts[3].as_ptr(), parts[3].len()) };
    status
}

fn bytes_of(buffer: EmetBytes) -> Vec<u8> {
    let bytes = if buffer.ptr.is_null() {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(buffer.ptr, buffer.len) }.to_vec()
    };
    unsafe { ffi::emet_buffer_free(buffer) };
    bytes
}

#[derive(Default)]
struct Spent {
    loads: (u64, u64),
    calls: (u64, u64),
    different: u64,
    by_function: BTreeMap<String, (u64, u64)>,
}

fn replay(events: &[Event], spent: &mut Spent, responses: &mut Vec<u8>) {
    let mut engines: HashMap<u64, *mut EmetEngine> = HashMap::new();
    let mut programs: HashMap<u64, *mut EmetProgram> = HashMap::new();
    let mut answers: HashMap<u64, VecDeque<HostAnswer>> = HashMap::new();
    for event in events {
        match event.tag {
            b'M' => {
                let engine = ffi::emet_engine_new();
                let spec = &event.parts[0];
                let mut diag = EmetBytes::empty();
                unsafe {
                    ffi::emet_engine_set_host_callback(engine, Some(host), std::ptr::null_mut());
                    ffi::emet_engine_register_host_module_cbor(
                        engine,
                        spec.as_ptr(),
                        spec.len(),
                        None,
                        std::ptr::null_mut(),
                        &raw mut diag,
                    );
                }
                bytes_of(diag);
                engines.insert(event.object, engine);
            }
            b'L' => {
                let files = &event.parts[0];
                let mut program = std::ptr::null_mut();
                let mut diag = EmetBytes::empty();
                let before = machine_instructions();
                let status = unsafe {
                    ffi::emet_load_memory_project(
                        engines[&event.object],
                        files.as_ptr(),
                        files.len(),
                        &raw mut program,
                        &raw mut diag,
                    )
                };
                spent.loads.0 += 1;
                spent.loads.1 += machine_instructions() - before;
                spent.different += u64::from(status != event.status);
                responses.extend(bytes_of(diag));
                let key = u64::from_le_bytes(event.parts[1][..].try_into().expect("a pointer"));
                if !program.is_null() {
                    programs.insert(key, program);
                }
            }
            b'H' => answers
                .entry(event.thread)
                .or_default()
                .push_back((event.parts.clone(), event.status)),
            b'C' => {
                *ANSWERS.lock().expect("answers") =
                    answers.remove(&event.thread).unwrap_or_default();
                let request = &event.parts[0];
                let mut out = EmetBytes::empty();
                let before = machine_instructions();
                let status = unsafe {
                    ffi::emet_call_cbor(
                        programs[&event.object],
                        request.as_ptr(),
                        request.len(),
                        &raw mut out,
                    )
                };
                let cost = machine_instructions() - before;
                let response = bytes_of(out);
                spent.calls.0 += 1;
                spent.calls.1 += cost;
                spent.different += u64::from(status != event.status || response != event.parts[1]);
                responses.extend(response);
                let name = emet::cbor::parse_cbor(request)
                    .ok()
                    .and_then(|req| Some(req.get("fn")?.as_str()?.to_owned()))
                    .unwrap_or_default();
                let entry = spent.by_function.entry(name).or_default();
                entry.0 += 1;
                entry.1 += cost;
            }
            b'F' => {
                if let Some(program) = programs.remove(&event.object) {
                    unsafe { ffi::emet_program_free(program) };
                }
            }
            _ => {}
        }
    }
    for program in programs.into_values() {
        unsafe { ffi::emet_program_free(program) };
    }
    for engine in engines.into_values() {
        unsafe { ffi::emet_engine_free(engine) };
    }
}

fn main() {
    let mut times = 1;
    let mut write = None;
    let mut records = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--times" => times = args.next().and_then(|n| n.parse().ok()).expect("a number"),
            "--write" => write = args.next(),
            _ => records.push(arg),
        }
    }
    unsafe { ffi::emet_set_parser_callback(Some(parse), Some(free), std::ptr::null_mut()) };
    let mut responses = Vec::new();
    for record in &records {
        let bytes = std::fs::read(record).expect("a readable record");
        let mut reader = Reader(&bytes);
        let events: Vec<Event> = std::iter::from_fn(|| reader.event()).collect();
        *SOURCES.lock().expect("sources") = Some(
            events
                .iter()
                .filter(|event| event.tag == b'P')
                .map(|event| {
                    (
                        event.parts[0].clone(),
                        (event.status, event.parts[1].clone()),
                    )
                })
                .collect(),
        );
        for _ in 0..times {
            let mut spent = Spent::default();
            responses.clear();
            replay(&events, &mut spent, &mut responses);
            println!(
                "{record}: loads={} {} calls={} {} different={}",
                spent.loads.0, spent.loads.1, spent.calls.0, spent.calls.1, spent.different
            );
            let mut rows: Vec<_> = spent.by_function.into_iter().collect();
            rows.sort_by_key(|(_, (_, cost))| std::cmp::Reverse(*cost));
            for (name, (calls, cost)) in rows.into_iter().take(12) {
                println!("  {name:<28} calls={calls:>6} instructions={cost:>14}");
            }
        }
        if let Some(file) = &write {
            std::fs::write(file, &responses).expect("a writable file");
        }
    }
    print!("{}", emet::ir_counts::report());
}
