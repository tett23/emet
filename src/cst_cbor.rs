//! Reads the CBOR of a peg-hs parse without syntax errors straight into a [`CstNode`].
//!
//! peg-hs writes the members of `{ cst, ast, errors }` and of every node in one fixed
//! order. This reader accepts only that order, so that it needs no intermediate tree, and
//! gives `None` for anything else. The caller then reads the payload with the general
//! decoder, which accepts any order and reports what is malformed (Emet ADR 0180).

use crate::peg_json::{CstElementType, CstNode, PegPos, PegRange};

/// The syntax tree of a payload of the form `{"cst": .., "ast": null, "errors": []}`.
pub(crate) fn decode_clean_cst(bytes: &[u8]) -> Option<CstNode> {
    let mut r = Reader { rest: bytes };
    r.literal(b"\xa3\x63cst")?;
    let cst = r.tree()?;
    r.literal(b"\x63ast\xf6\x66errors\x80")?;
    r.rest.is_empty().then_some(cst)
}

struct Reader<'a> {
    rest: &'a [u8],
}

impl<'a> Reader<'a> {
    fn literal(&mut self, expected: &[u8]) -> Option<()> {
        self.rest = self.rest.strip_prefix(expected)?;
        Some(())
    }

    /// The argument of an item of `major`, in its shortest encoding.
    fn arg(&mut self, major: u8) -> Option<usize> {
        let (&head, rest) = self.rest.split_first()?;
        if head >> 5 != major {
            return None;
        }
        let info = head & 0x1f;
        if info <= 23 {
            self.rest = rest;
            return Some(usize::from(info));
        }
        let (width, least) = match info {
            24 => (1, 24),
            25 => (2, 0x100),
            26 => (4, 0x1_0000),
            27 => (8, 0x1_0000_0000),
            _ => return None,
        };
        let (digits, rest) = rest.split_at_checked(width)?;
        let value = digits
            .iter()
            .fold(0_u64, |acc, &digit| acc << 8 | u64::from(digit));
        self.rest = rest;
        (value >= least)
            .then(|| usize::try_from(value).ok())
            .flatten()
    }

    fn text(&mut self) -> Option<&'a str> {
        let len = self.arg(3)?;
        let (text, rest) = self.rest.split_at_checked(len)?;
        self.rest = rest;
        std::str::from_utf8(text).ok()
    }

    fn position(&mut self) -> Option<PegPos> {
        self.literal(b"\xa3\x66offset")?;
        let offset = self.arg(0)?;
        self.literal(b"\x64line")?;
        let line = self.arg(0)?;
        self.literal(b"\x66column")?;
        let column = self.arg(0)?;
        Some(PegPos {
            offset,
            line,
            column,
        })
    }

    /// One node without its children, and the number of children that follow.
    fn head(&mut self) -> Option<(CstNode, usize)> {
        self.literal(b"\xa5\x64type")?;
        let node_type = match self.text()? {
            "rule" => CstElementType::Rule,
            "error" => CstElementType::Error,
            "token" => CstElementType::Token,
            _ => return None,
        };
        self.literal(b"\x64kind")?;
        let kind = self.text()?.to_owned();
        self.literal(b"\x65label")?;
        let label = if self.literal(b"\xf6").is_some() {
            None
        } else {
            Some(self.text()?.to_owned())
        };
        self.literal(b"\x65range\xa2\x65start")?;
        let start = self.position()?;
        self.literal(b"\x63end")?;
        let end = self.position()?;
        let (text, children) = if node_type == CstElementType::Token {
            self.literal(b"\x64text")?;
            (Some(self.text()?.to_owned()), 0)
        } else {
            self.literal(b"\x68children")?;
            (None, self.arg(4)?)
        };
        // Every child takes at least one byte, so a longer count is malformed.
        if children > self.rest.len() {
            return None;
        }
        let node = CstNode {
            node_type,
            kind,
            label,
            range: PegRange { start, end },
            children: Vec::with_capacity(children),
            text,
        };
        Some((node, children))
    }

    /// A tree of any depth, read without recursion (Emet ADR 0068).
    fn tree(&mut self) -> Option<CstNode> {
        let mut open: Vec<(CstNode, usize)> = Vec::new();
        loop {
            let (mut done, children) = self.head()?;
            if children > 0 {
                open.push((done, children));
                continue;
            }
            loop {
                let Some((parent, remaining)) = open.last_mut() else {
                    return Some(done);
                };
                parent.children.push(done);
                *remaining -= 1;
                if *remaining > 0 {
                    break;
                }
                (done, _) = open.pop()?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diagnostic::DiagnosticBag;
    use crate::peg_json::{PegParseOutput, decode_peg_cbor, decode_peg_cbor_generally};

    const POS: &[u8] = b"\xa3\x66offset\x18\x18\x64line\x01\x66column\x02";

    fn node(ty: &str, rest: &[u8]) -> Vec<u8> {
        let mut out = b"\xa5\x64type".to_vec();
        out.push(0x60 | u8::try_from(ty.len()).unwrap());
        out.extend_from_slice(ty.as_bytes());
        out.extend_from_slice(b"\x64kind\x62Ab\x65label\xf6\x65range\xa2\x65start");
        out.extend_from_slice(POS);
        out.extend_from_slice(b"\x63end");
        out.extend_from_slice(POS);
        out.extend_from_slice(rest);
        out
    }

    fn payload(cst: &[u8]) -> Vec<u8> {
        [b"\xa3\x63cst", cst, b"\x63ast\xf6\x66errors\x80"].concat()
    }

    fn nested() -> Vec<u8> {
        let token = node("token", "\x64text\x63あ".as_bytes());
        let empty = node("error", b"\x68children\x80");
        let inner = node("rule", &[b"\x68children\x81".as_slice(), &token].concat());
        let kids = [b"\x68children\x83".as_slice(), &inner, &empty, &token].concat();
        payload(&node("rule", &kids))
    }

    /// The tree or the diagnostics of a decoder, for a comparison.
    fn outcome(result: Result<PegParseOutput, DiagnosticBag>) -> String {
        format!("{result:?}")
    }

    fn general(bytes: &[u8]) -> String {
        outcome(decode_peg_cbor_generally(bytes))
    }

    /// Asserts that the decoder of the entry points gives what the general one gives.
    fn assert_agrees(bytes: &[u8], what: &str) {
        assert_eq!(outcome(decode_peg_cbor(bytes)), general(bytes), "{what}");
    }

    #[test]
    fn adr0180_i6_clean_reader_agrees_with_the_general_decoder() {
        let bytes = nested();
        let tree = decode_clean_cst(&bytes).expect("the form that peg-hs writes");
        assert_eq!(tree.children.len(), 3);
        assert_eq!(tree.children[0].children[0].text.as_deref(), Some("あ"));
        assert_agrees(&bytes, "whole");
        for end in 0..bytes.len() {
            assert_eq!(decode_clean_cst(&bytes[..end]), None, "cut at {end}");
            assert_agrees(&bytes[..end], "cut");
        }
        let longer = [bytes.as_slice(), b"\0"].concat();
        assert_eq!(decode_clean_cst(&longer), None);
        assert_agrees(&longer, "a byte after the end");
        for at in 0..bytes.len() {
            for bit in 0..8 {
                let mut changed = bytes.clone();
                changed[at] ^= 1 << bit;
                assert_agrees(&changed, &format!("bit {bit} of byte {at}"));
            }
        }
    }

    #[test]
    fn adr0180_i6_other_forms_go_to_the_general_decoder() {
        let token = node("token", b"\x64text\x61a");
        let error_end = [POS, b"\x63end".as_slice(), POS].concat();
        let syntax_error = [
            b"\xa5\x65label\xf6\x65range\xa2\x65start".as_slice(),
            &error_end,
            b"\x67message\x61m\x68rendered\x61r\x68expected\x80",
        ]
        .concat();
        let forms: [(&str, Vec<u8>, bool); 5] = [
            (
                "a length that is not the shortest",
                payload(&node("token", b"\x64text\x78\x01a")),
                false,
            ),
            (
                "another order of the members of the payload",
                [b"\xa3\x63ast\xf6\x63cst".as_slice(), &token, b"\x66errors\x80"].concat(),
                true,
            ),
            (
                "another order of the members of a node",
                payload(
                    &[
                        b"\xa5\x64text\x61a\x64type\x65token\x64kind\x62Ab\x65label\xf6\x65range\xa2\x65start"
                            .as_slice(),
                        &error_end,
                    ]
                    .concat(),
                ),
                true,
            ),
            (
                "an AST",
                [b"\xa3\x63cst".as_slice(), &token, b"\x63ast\x61a\x66errors\x80"].concat(),
                true,
            ),
            (
                "a syntax error",
                [
                    b"\xa3\x63cst".as_slice(),
                    &token,
                    b"\x63ast\xf6\x66errors\x81",
                    &syntax_error,
                ]
                .concat(),
                true,
            ),
        ];
        for (what, bytes, accepted) in forms {
            assert_eq!(decode_clean_cst(&bytes), None, "{what}");
            assert_agrees(&bytes, what);
            assert_eq!(
                decode_peg_cbor_generally(&bytes).is_ok(),
                accepted,
                "{what}: {}",
                general(&bytes)
            );
        }
    }

    #[test]
    fn adr0180_i6_clean_reader_reads_a_deep_tree() {
        const DEPTH: usize = 200_000;
        let open = node("rule", b"\x68children\x81");
        let leaf = node("token", b"\x64text\x60");
        let bytes = payload(&[open.repeat(DEPTH), leaf].concat());
        let tree = decode_clean_cst(&bytes).expect("a deep tree");
        assert_eq!(tree.children.len(), 1);
    }
}
