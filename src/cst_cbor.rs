//! Reads the CBOR of a peg-hs parse without syntax errors straight into a [`CstNode`].
//!
//! peg-hs writes the members of `{ cst, ast, errors }` and of every node in one fixed
//! order. This reader accepts only that order, so that it needs no intermediate tree, and
//! gives `None` for anything else. The caller then reads the payload with the general
//! decoder, which accepts any order and reports what is malformed.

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

    fn general(bytes: &[u8]) -> Result<CstNode, String> {
        crate::peg_json::decode_peg_cbor_generally(bytes)
            .map(|out| out.cst.clone())
            .map_err(|bag| format!("{bag:?}"))
    }

    #[test]
    fn reads_the_tree_of_the_general_decoder() {
        let bytes = nested();
        let tree = decode_clean_cst(&bytes).expect("the form that peg-hs writes");
        assert_eq!(general(&bytes), Ok(tree.clone()));
        assert_eq!(tree.children.len(), 3);
        assert_eq!(tree.children[0].children[0].text.as_deref(), Some("あ"));
    }

    #[test]
    fn never_accepts_what_the_general_decoder_rejects() {
        let bytes = nested();
        for end in 0..bytes.len() {
            assert_eq!(decode_clean_cst(&bytes[..end]), None, "cut at {end}");
        }
        assert_eq!(decode_clean_cst(&[bytes.as_slice(), b"\0"].concat()), None);
        for at in 0..bytes.len() {
            for flip in [1_u8, 2, 4, 8, 16, 32, 64, 128, 255] {
                let mut changed = bytes.clone();
                changed[at] ^= flip;
                if let Some(tree) = decode_clean_cst(&changed) {
                    assert_eq!(general(&changed), Ok(tree), "byte {at} ^ {flip}");
                }
            }
        }
    }

    #[test]
    fn leaves_long_encodings_and_syntax_errors_to_the_general_decoder() {
        let long = payload(&node("token", b"\x64text\x78\x01a"));
        assert_eq!(decode_clean_cst(&long), None);
        assert!(general(&long).is_err());
        let token = node("token", b"\x64text\x61a");
        let ast = [
            b"\xa3\x63cst".as_slice(),
            &token,
            b"\x63ast\x61a\x66errors\x80",
        ]
        .concat();
        assert_eq!(decode_clean_cst(&ast), None);
        assert!(general(&ast).is_ok());
    }

    #[test]
    fn reads_and_drops_a_deep_tree() {
        const DEPTH: usize = 200_000;
        let open = node("rule", b"\x68children\x81");
        let leaf = node("token", b"\x64text\x60");
        let bytes = payload(&[open.repeat(DEPTH), leaf].concat());
        let tree = decode_clean_cst(&bytes).expect("a deep tree");
        assert_eq!(tree.children.len(), 1);
    }
}
