#![cfg(feature = "haskell-import")]
//! `std::Haskell` converts the byte strings of Haskell, which can be parts of other byte
//! strings, and copies only such parts (Emet ADR 0160).

mod haskell_project;
#[path = "support/wasmtime.rs"]
mod wasmtime;

use haskell_project::{Project, assert_runs};

/// `bytes n` is a byte string of `2 ** n` bytes.
const HEADER: &str = "import std::Haskell
import std::ByteString

double :: Int -> ByteString -> ByteString
double n b = n == 0 ? b : double (n - 1) (ByteString.append b b)

bytes :: Int -> ByteString
bytes n = double n (ByteString.pack [7])

";

const PARTS_HS: &str = "module Parts (dropOne, takeTwo, nothing, middle, whole, size, Box (..), box, unbox, listed, firstOf, mapped, lookupOne, same) where
import qualified Data.ByteString as B
import qualified Data.Map as Map

dropOne, takeTwo, nothing, middle, whole :: B.ByteString -> B.ByteString
dropOne = B.drop 1
takeTwo = B.take 2
nothing b = B.drop 2 (B.take 2 b)
middle = B.take 2 . B.drop 1
whole b = B.concat [B.take 1 b, B.drop 1 b]

size :: B.ByteString -> Int
size b = sum (map fromIntegral (B.unpack b)) + 1000 * B.length b

data Box = Box Int B.ByteString

box :: B.ByteString -> Box
box b = Box 1 (middle b)

unbox :: Box -> B.ByteString
unbox (Box _ b) = b

listed :: B.ByteString -> [B.ByteString]
listed b = [middle b, b]

firstOf :: [B.ByteString] -> B.ByteString
firstOf (b : _) = b
firstOf [] = B.empty

mapped :: B.ByteString -> Map.Map Int B.ByteString
mapped b = Map.fromList [(1, middle b), (2, b)]

lookupOne :: Map.Map Int B.ByteString -> B.ByteString
lookupOne m = Map.findWithDefault B.empty 1 m

same :: a -> a
same x = x
";

/// Runs one check a line, and prints the number of the first that fails, or 0.
fn assert_checks(label: &str, hs: &[(&str, &str)], decls: &str, checks: &[&str]) {
    let first = checks
        .iter()
        .enumerate()
        .rev()
        .fold("0".to_owned(), |rest, (i, check)| {
            format!("(({check}) ? {rest} : {})", i + 1)
        });
    let main = format!("{HEADER}{decls}\npub main :: Int\nmain = {first}\n");
    assert_runs(label, hs, &main, "0");
}

#[test]
fn adr0160_i1_byte_strings_round_trip() {
    assert_checks(
        "round trip",
        &[("Parts.hs", PARTS_HS)],
        "import h::{same}

trip :: ByteString -> Bool
trip b = Haskell.toByteString (Haskell.fromByteString b) == b && Haskell.toByteString (same (Haskell.fromByteString b)) == b
",
        &[
            "trip (ByteString.pack [])",
            "trip (ByteString.pack [0, 127, 255])",
            "ByteString.length (bytes 20) == 1048576",
            "trip (bytes 20)",
        ],
    );
}

const FROM: &str = "
from :: List Nat -> hs::Data::ByteString::ByteString
from b = Haskell.fromByteString (ByteString.pack b)

is :: hs::Data::ByteString::ByteString -> List Nat -> Bool
is h b = Haskell.toByteString h == ByteString.pack b
";

#[test]
fn adr0160_i2_slices_reach_emet() {
    assert_checks(
        "slices",
        &[("Parts.hs", PARTS_HS)],
        &format!("import h::{{dropOne, takeTwo, nothing, middle, whole, size}}\n{FROM}"),
        &[
            "is (dropOne (from [0, 127, 255])) [127, 255]",
            "is (takeTwo (from [0, 127, 255])) [0, 127]",
            "is (nothing (from [0, 127, 255])) []",
            "is (dropOne (from [])) []",
            "is (middle (from [1, 2, 3, 4])) [2, 3]",
            "is (dropOne (dropOne (from [1, 2, 3, 4]))) [3, 4]",
            "is (whole (from [1, 2, 3, 4])) [1, 2, 3, 4]",
            "ByteString.length (Haskell.toByteString (dropOne (Haskell.fromByteString (bytes 20)))) == 1048575",
            // Haskell reads the value that Emet makes from a slice.
            "Haskell.toInt (size (Haskell.fromByteString (Haskell.toByteString (middle (from [1, 2, 3, 4]))))) == 2005",
        ],
    );
}

#[test]
fn adr0160_i2_slices_pass_through_fields_and_type_variables() {
    assert_checks(
        "fields, lists, maps and type variables",
        &[("Parts.hs", PARTS_HS)],
        &format!(
            "import h::{{middle, size, Box, box, unbox, listed, firstOf, mapped, lookupOne, same}}
{FROM}
whole :: hs::Data::ByteString::ByteString
whole = from [1, 2, 3, 4]

field :: Box -> hs::Data::ByteString::ByteString
field b = case b of {{ Box _ x -> x }}

both :: hs::Data::ByteString::ByteString -> Bool
both b = is b [2, 3] && Haskell.toInt (size b) == 2005

heads :: List hs::Data::ByteString::ByteString -> Bool
heads bs = case bs of {{ [] -> False; b : _ -> both b }}
"
        ),
        &[
            "both (middle whole)",
            "both (field (box whole))",
            "both (unbox (box whole))",
            "both (field (Box (Haskell.fromInt 1) (middle whole)))",
            "both (unbox (Box (Haskell.fromInt 1) (middle whole)))",
            "heads (Haskell.toList (listed whole))",
            "both (firstOf (listed whole))",
            "both (firstOf (Haskell.fromList [middle whole]))",
            "both (lookupOne (mapped whole))",
            "both (same (middle whole))",
            "both (firstOf (same (listed whole)))",
        ],
    );
}

#[test]
fn adr0160_i2_haskell_passes_slices_to_emet() {
    let hs = "module Calls (onMiddle) where
import qualified Data.ByteString as B

onMiddle :: (B.ByteString -> B.ByteString) -> B.ByteString -> Int
onMiddle f b = sum (map fromIntegral (B.unpack (B.drop 1 (f (B.take 3 (B.drop 1 b))))))
";
    assert_checks(
        "Haskell calls an Emet function",
        &[("Calls.hs", hs)],
        &format!(
            "import h::{{onMiddle}}
{FROM}
reversed :: hs::Data::ByteString::ByteString -> hs::Data::ByteString::ByteString
reversed b = is b [2, 3, 4] ? Haskell.fromByteString (ByteString.reverse (Haskell.toByteString b)) : from []
"
        ),
        &["Haskell.toInt (onMiddle (Haskell.fromFun reversed) (from [1, 2, 3, 4, 5])) == 5"],
    );
}

/// The same through a module of Haskell that imports the Emet module.
#[test]
fn adr0160_i2_haskell_passes_slices_to_an_imported_emet_function() {
    let hs = "module Calls (onMiddle) where
import qualified Data.ByteString as B
import Main (reversed)

onMiddle :: B.ByteString -> Int
onMiddle b = sum (map fromIntegral (B.unpack (B.drop 1 (reversed (B.take 3 (B.drop 1 b))))))
";
    assert_checks(
        "Haskell imports an Emet function",
        &[("Calls.hs", hs)],
        &format!(
            "import h::{{onMiddle}}
{FROM}
pub reversed :: hs::Data::ByteString::ByteString -> hs::Data::ByteString::ByteString
reversed b = is b [2, 3, 4] ? Haskell.fromByteString (ByteString.reverse (Haskell.toByteString b)) : from []
"
        ),
        &["Haskell.toInt (onMiddle (from [1, 2, 3, 4, 5])) == 5"],
    );
}

#[test]
fn adr0160_i3_whole_values_are_not_copied() {
    // All results stay alive, so that each copy would need its own 1 MiB.
    let project = |trips: usize| {
        let main = format!(
            "{HEADER}import h::{{same}}

trips :: Int -> ByteString -> List ByteString -> List ByteString
trips n b done = n == 0 ? done : trips (n - 1) b (Haskell.toByteString (same (Haskell.fromByteString b)) : done)

total :: List ByteString -> Int -> Int
total bs n = case bs of {{ [] -> n; b : rest -> total rest (n + ByteString.length b) }}

pub main :: Int
main = total (trips {trips} (bytes 20) []) 0
"
        );
        let p = Project::new(&[("Parts.hs", PARTS_HS)], &main);
        p.assert_runs("round trips", &(trips << 20).to_string());
        p.least_wasm_memory()
    };
    let (one, many) = (project(1), project(1000));
    assert!(
        many < one + (1 << 20),
        "{one} bytes for 1 round trip, {many} bytes for 1000"
    );
}
