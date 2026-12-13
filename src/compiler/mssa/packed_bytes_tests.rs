use super::*;

const BYTES_VM_SOURCE: &str = r#"
import std::Bytes
pub main :: Bytes -> Bytes
main bytes = use (Bytes.slice 1 (Bytes.length bytes - 1)) bytes
use :: (Bytes -> Bytes) -> Bytes -> Bytes
use f bytes = f bytes
"#;

#[test]
fn adr0051_a1_vm_slices_share_buffer() {
    let mut diagnostics = DiagnosticBag::new();
    let module =
        crate::syntax::parse_module("packed.emet", BYTES_VM_SOURCE, &mut diagnostics).unwrap();
    let core = crate::compiler::mcore::lower_module_to_mcore(&module).unwrap();
    let ssa = lower_mcore_to_mssa(&core).unwrap();
    let cfg = EvalConfig::default();
    let mut vm = Vm::new(&ssa, &cfg);
    let entry = vm.funcs["main"];
    for len in [0_usize, 1, 1 << 20] {
        let bytes: Vec<u8> = (0..len).map(|i| i as u8).collect();
        let original = ByteSlice::new(bytes.as_slice());
        let selected = vm
            .call_func(entry, vec![VmVal::Bytes(original.clone())], 0)
            .unwrap();
        let VmVal::Bytes(ref selected_slice) = selected else {
            panic!("mSSA Bytes must use packed storage");
        };
        let start = 1.min(len);
        let end = len.saturating_sub(1).max(start);
        assert!(original.shares_buffer(selected_slice));
        assert_eq!(selected_slice.byte_range(), start..end);
        assert_eq!(selected_slice.as_slice(), &bytes[start..end]);
        assert_eq!(
            vm_to_value(selected),
            crate::runtime::bytes_to_value(&bytes[start..end])
        );
    }
}

#[test]
fn adr0051_a2_vm_bytes_public_round_trip() {
    for optimize in [false, true] {
        let output = crate::compiler::compile_and_run_compiled(
            "packed.emet",
            BYTES_VM_SOURCE,
            "main",
            vec![crate::runtime::bytes_to_value(&[0, 1, 128, 255])],
            &EvalConfig::default(),
            &crate::compiler::BuildConfig {
                optimize,
                ..crate::compiler::BuildConfig::default()
            },
        )
        .unwrap();
        assert_eq!(output.value, crate::runtime::bytes_to_value(&[1, 128]));
    }
}

#[test]
fn adr0051_a2_vm_bytes_operations_match_direct_evaluation() {
    let source = r#"
import std::Bytes
pub main :: Bytes -> (Bytes, Bytes, List Nat, Maybe String, Maybe Nat, Bool, Int)
main bytes = (Bytes.concat (Bytes.singleton 0) (Bytes.fromString "a"), Bytes.sha256 (Bytes.concatList [Bytes.empty, bytes]), Bytes.toList (Bytes.fromList [1, 2, 255]), Bytes.toString bytes, Bytes.index bytes 0, Bytes.null bytes, Bytes.length bytes)
"#;
    let eval = EvalConfig::default();
    let build = crate::compiler::BuildConfig::default();
    for input in [&b""[..], &b"a"[..], &[255][..]] {
        let args = vec![crate::runtime::bytes_to_value(input)];
        let direct =
            crate::eval::compile_and_eval("packed.emet", source, "main", args.clone(), &eval)
                .unwrap();
        let vm = crate::compiler::compile_and_run_compiled(
            "packed.emet",
            source,
            "main",
            args,
            &eval,
            &build,
        )
        .unwrap();
        assert_eq!(vm.value, direct.value);
    }
}
