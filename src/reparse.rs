//! Reuse of the parses of top-level declarations in the language server (Emet ADR 0072).
//!
//! The parse of the previous version of a document is kept as an [`ElementTable`]: the
//! children of `Module`, grouped into `Item`s (a `TopDecl` with its `DeclEnd`, or a
//! `BadDecl`) and the separators between them. [`reparse`] parses only the items around
//! the changed range, accepts the result when its last item equals the item after the
//! range (the anchor), and parses the whole document when three ranges fail.

use std::ops::Range;

use crate::diagnostic::DiagnosticBag;
use crate::peg_json::{CstElementType, CstNode, PegParseOutput, PegSyntaxError};

/// A parser of whole documents with `Module` of `grammar/Emet.hpeg`.
pub type Parse<'a> = dyn Fn(&str) -> Result<PegParseOutput, DiagnosticBag> + 'a;

/// The range parses tried before the whole document is parsed (Emet ADR 0072 I4).
pub const MAX_RANGE_PARSES: usize = 3;

/// What an element of the table is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElementKind {
    /// An `Item` of `Module`.
    Item,
    /// Separators and trivia between items.
    Between,
}

/// One top-level element of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Element {
    /// Byte range in the text of the table.
    pub range: Range<usize>,
    pub kind: ElementKind,
    /// Syntax errors inside `range`.
    pub errors: Vec<PegSyntaxError>,
    /// The children of the root that make up the element.
    children: Range<usize>,
}

/// The parse of one version of a document, by top-level element.
#[derive(Debug, Clone)]
pub struct ElementTable {
    text: String,
    root: CstNode,
    elements: Vec<Element>,
    /// Syntax errors that lie in no element, such as those of a root that is not `Module`.
    stray: Vec<PegSyntaxError>,
}

/// The result of [`reparse`] and the parses it ran.
#[derive(Debug, Clone)]
pub struct Reparsed {
    pub table: ElementTable,
    pub range_parses: usize,
    pub full_parses: usize,
}

impl ElementTable {
    /// Splits the output of a parse of `text` into elements.
    #[must_use]
    pub fn new(text: String, out: PegParseOutput) -> Self {
        let PegParseOutput { cst, errors, .. } = out;
        let groups = if is_module(&cst) {
            group_children(&cst.children)
        } else {
            Vec::new()
        };
        let (elements, stray) = assign_errors(&cst.children, groups, errors);
        Self {
            text,
            root: cst,
            elements,
            stray,
        }
    }

    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The tree of the whole document.
    #[must_use]
    pub const fn cst(&self) -> &CstNode {
        &self.root
    }

    #[must_use]
    pub fn elements(&self) -> &[Element] {
        &self.elements
    }

    /// The syntax errors of the whole document, in the order of the elements.
    #[must_use]
    pub fn errors(&self) -> Vec<PegSyntaxError> {
        self.elements
            .iter()
            .flat_map(|e| e.errors.iter())
            .chain(self.stray.iter())
            .cloned()
            .collect()
    }

    /// The element that `offset` lies in: an `Item` whose range contains it with both
    /// ends, else the element whose range contains it.
    #[must_use]
    pub fn element_at(&self, offset: usize) -> Option<usize> {
        element_index_at(&self.elements, offset)
    }

    /// Calls `f` with the text before element `index` and a `Module` tree of the elements
    /// before it (Emet ADR 0072, documents with syntax errors).
    pub fn with_prefix<R>(&mut self, index: usize, f: impl FnOnce(&str, &CstNode) -> R) -> R {
        let (cut, child) = self
            .elements
            .get(index)
            .map_or((self.text.len(), self.root.children.len()), |e| {
                (e.range.start, e.children.start)
            });
        let tail = self.root.children.split_off(child);
        let end = self.root.range.end.offset;
        self.root.range.end.offset = cut;
        let result = f(&self.text[..cut], &self.root);
        self.root.range.end.offset = end;
        self.root.children.extend(tail);
        result
    }

    /// Whether two tables have the same tree (kind, children, leaf text and offsets) and
    /// the same syntax errors (label and offset).
    #[must_use]
    pub fn same_parse(&self, other: &Self) -> bool {
        self.text == other.text
            && same_shape(&self.root, &other.root, 0)
            && error_keys(&self.errors(), 0) == error_keys(&other.errors(), 0)
    }

    /// A one-line-per-element summary of the table, for `EMET_LSP_REPARSE_CHECK`.
    #[must_use]
    pub fn summary(&self) -> String {
        let elements = self.elements.iter().map(|e| {
            format!(
                "{:?} {}..{} {:?} {:?}\n",
                e.kind,
                e.range.start,
                e.range.end,
                self.root.children[e.children.clone()]
                    .iter()
                    .map(|c| c.kind.as_str())
                    .collect::<Vec<_>>(),
                error_keys(&e.errors, 0)
            )
        });
        std::iter::once(format!(
            "root {} {:?}, {} elements, stray errors {:?}\n",
            self.root.kind,
            self.root.node_type,
            self.elements.len(),
            error_keys(&self.stray, 0)
        ))
        .chain(elements)
        .collect()
    }
}

fn is_module(n: &CstNode) -> bool {
    n.node_type == CstElementType::Rule && n.kind == "Module"
}

/// Groups the children of `Module`: a `DeclEnd` closes the item before it, any other
/// rule or error starts an item, and runs of tokens are the elements between items.
fn group_children(children: &[CstNode]) -> Vec<(ElementKind, Range<usize>)> {
    children
        .iter()
        .enumerate()
        .fold(Vec::new(), |mut groups, (i, c)| {
            let kind = if c.node_type == CstElementType::Token {
                ElementKind::Between
            } else {
                ElementKind::Item
            };
            let joins = match groups.last() {
                Some((ElementKind::Between, _)) => kind == ElementKind::Between,
                Some((ElementKind::Item, r)) => {
                    c.kind == "DeclEnd" && children[r.end - 1].kind != "DeclEnd"
                }
                None => false,
            };
            match groups.last_mut() {
                Some((_, r)) if joins => r.end = i + 1,
                _ => groups.push((kind, i..i + 1)),
            }
            groups
        })
}

fn element_index_at(elements: &[Element], offset: usize) -> Option<usize> {
    elements
        .iter()
        .position(|e| {
            e.kind == ElementKind::Item && e.range.start <= offset && offset <= e.range.end
        })
        .or_else(|| {
            elements
                .iter()
                .position(|e| e.range.start <= offset && offset < e.range.end)
        })
        .or_else(|| {
            elements
                .last()
                .filter(|e| e.range.end == offset)
                .map(|_| elements.len() - 1)
        })
}

/// Builds the elements of the groups of the children of `Module` and gives each syntax
/// error to the element it lies in. The errors that lie in no element are returned apart.
fn assign_errors(
    children: &[CstNode],
    groups: Vec<(ElementKind, Range<usize>)>,
    errors: Vec<PegSyntaxError>,
) -> (Vec<Element>, Vec<PegSyntaxError>) {
    let elements: Vec<Element> = groups
        .into_iter()
        .map(|(kind, r)| Element {
            range: children[r.start].range.start.offset..children[r.end - 1].range.end.offset,
            kind,
            errors: Vec::new(),
            children: r,
        })
        .collect();
    errors
        .into_iter()
        .fold((elements, Vec::new()), |(mut elements, mut stray), e| {
            match element_index_at(&elements, e.range.start.offset) {
                Some(i) => elements[i].errors.push(e),
                None => stray.push(e),
            }
            (elements, stray)
        })
}

/// Shifts the offsets of a subtree by `delta` bytes, without recursion. Lines and
/// columns are left as they are (Emet ADR 0072).
fn shift_tree(node: &mut CstNode, delta: isize) {
    if delta == 0 {
        return;
    }
    let mut stack = vec![node];
    while let Some(n) = stack.pop() {
        n.range.start.offset = n.range.start.offset.saturating_add_signed(delta);
        n.range.end.offset = n.range.end.offset.saturating_add_signed(delta);
        stack.extend(n.children.iter_mut());
    }
}

fn shift_error(e: &mut PegSyntaxError, delta: isize) {
    e.range.start.offset = e.range.start.offset.saturating_add_signed(delta);
    e.range.end.offset = e.range.end.offset.saturating_add_signed(delta);
}

fn error_keys(errors: &[PegSyntaxError], delta: isize) -> Vec<(Option<String>, usize, usize)> {
    let mut keys: Vec<_> = errors
        .iter()
        .map(|e| {
            (
                e.label.clone(),
                e.range.start.offset.saturating_add_signed(delta),
                e.range.end.offset.saturating_add_signed(delta),
            )
        })
        .collect();
    keys.sort();
    keys
}

/// Whether `b` is `a` with its offsets moved by `delta`: the same kinds, labels, leaf
/// texts and children.
fn same_shape(a: &CstNode, b: &CstNode, delta: isize) -> bool {
    let mut stack = vec![(a, b)];
    while let Some((x, y)) = stack.pop() {
        let same = x.node_type == y.node_type
            && x.kind == y.kind
            && x.label == y.label
            && x.text == y.text
            && x.range.start.offset.saturating_add_signed(delta) == y.range.start.offset
            && x.range.end.offset.saturating_add_signed(delta) == y.range.end.offset
            && x.children.len() == y.children.len();
        if !same {
            return false;
        }
        stack.extend(x.children.iter().zip(y.children.iter()));
    }
    true
}

/// Parses the whole of `text`.
pub fn full_parse(text: &str, parse: &Parse<'_>) -> Result<ElementTable, DiagnosticBag> {
    parse(text).map(|out| ElementTable::new(text.to_owned(), out))
}

/// The changed range of `old`: the bytes between the common prefix and the common suffix
/// of the two texts, as `(start, end)` in `old`.
fn changed_range(old: &str, new: &str) -> (usize, usize) {
    let prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    (prefix, old.len() - suffix)
}

/// The table of a range parse whose text starts at byte `base` of the document.
fn range_table(mut out: PegParseOutput, base: usize) -> ElementTable {
    let delta = isize::try_from(base).unwrap_or(isize::MAX);
    shift_tree(&mut out.cst, delta);
    out.errors.iter_mut().for_each(|e| shift_error(e, delta));
    ElementTable::new(String::new(), out)
}

/// Whether a range parse may be used: its root is `Module`, every syntax error has a label
/// and lies in an element, and its last `Item` equals the anchor moved by `delta`.
fn fits(prev: &ElementTable, piece: &ElementTable, anchor: Option<usize>, delta: isize) -> bool {
    let sound = is_module(&piece.root)
        && piece.stray.is_empty()
        && piece
            .elements
            .iter()
            .all(|e| e.errors.iter().all(|err| err.label.is_some()));
    sound
        && anchor.is_none_or(|ai| {
            let old = &prev.elements[ai];
            piece.elements.last().is_some_and(|new| {
                new.kind == ElementKind::Item
                    && new.range.start == old.range.start.saturating_add_signed(delta)
                    && new.range.end == old.range.end.saturating_add_signed(delta)
                    && new.children.len() == old.children.len()
                    && prev.root.children[old.children.clone()]
                        .iter()
                        .zip(&piece.root.children[new.children.clone()])
                        .all(|(a, b)| same_shape(a, b, delta))
                    && error_keys(&old.errors, delta) == error_keys(&new.errors, 0)
            })
        })
}

/// Whether an element of `prev` before element `first` has a syntax error at the start of
/// `first`. [`assign_errors`] gives an error between two items to the item before it, and a
/// parse from `first` would report the error of `first` again.
fn has_error_at_start(prev: &ElementTable, first: Option<usize>) -> bool {
    first.is_some_and(|f| {
        let start = prev.elements[f].range.start;
        prev.elements[..f]
            .iter()
            .flat_map(|e| &e.errors)
            .any(|e| e.range.start.offset >= start)
    })
}

/// Builds the table of `text` from the elements of `prev` before element `first`, the
/// elements of the accepted range parse, and the elements of `prev` after the anchor,
/// whose offsets are moved by `delta`.
fn splice(
    prev: ElementTable,
    piece: ElementTable,
    first: Option<usize>,
    anchor: Option<usize>,
    delta: isize,
    text: &str,
) -> ElementTable {
    let ElementTable {
        mut root,
        elements: mut old_elements,
        ..
    } = prev;
    let ElementTable {
        root: mut piece_root,
        elements: piece_elements,
        ..
    } = piece;
    let mut old_children = std::mem::take(&mut root.children);
    let keep_elements = first.unwrap_or(0);
    let keep_children = first.map_or(0, |f| old_elements[f].children.start);
    let (suffix_elements, suffix_children) = anchor
        .map_or((old_elements.len(), old_children.len()), |ai| {
            (ai + 1, old_elements[ai].children.end)
        });
    let mut tail_children = old_children.split_off(suffix_children);
    old_children.truncate(keep_children);
    tail_children.iter_mut().for_each(|c| shift_tree(c, delta));
    let tail_elements = old_elements.split_off(suffix_elements);
    old_elements.truncate(keep_elements);
    let piece_children = std::mem::take(&mut piece_root.children);
    let piece_at = keep_children;
    let tail_at = keep_children + piece_children.len();
    let elements = old_elements
        .into_iter()
        .chain(piece_elements.into_iter().map(|e| Element {
            children: e.children.start + piece_at..e.children.end + piece_at,
            ..e
        }))
        .chain(tail_elements.into_iter().map(|e| {
            Element {
                range: e.range.start.saturating_add_signed(delta)
                    ..e.range.end.saturating_add_signed(delta),
                errors: e
                    .errors
                    .into_iter()
                    .map(|mut err| {
                        shift_error(&mut err, delta);
                        err
                    })
                    .collect(),
                children: e.children.start - suffix_children + tail_at
                    ..e.children.end - suffix_children + tail_at,
                kind: e.kind,
            }
        }))
        .collect();
    root.children = old_children
        .into_iter()
        .chain(piece_children)
        .chain(tail_children)
        .collect();
    root.range.end.offset = text.len();
    ElementTable {
        text: text.to_owned(),
        root,
        elements,
        stray: Vec::new(),
    }
}

/// Parses `text`, the version after `prev`, reusing the elements of `prev` that the
/// change does not touch (Emet ADR 0072).
///
/// The range is the items that overlap or touch the changed range (or the item before
/// it), one item before them and one after them (the anchor). A range parse is used when
/// its last item equals the anchor; otherwise the range grows by one item on each side.
/// After [`MAX_RANGE_PARSES`] failures the whole document is parsed once.
///
/// # Errors
///
/// Returns the diagnostics of the parser when it fails to give a tree.
pub fn reparse(
    prev: ElementTable,
    text: &str,
    parse: &Parse<'_>,
) -> Result<Reparsed, DiagnosticBag> {
    if prev.text == text {
        return Ok(Reparsed {
            table: prev,
            range_parses: 0,
            full_parses: 0,
        });
    }
    if !is_module(&prev.root) || !prev.stray.is_empty() {
        return full_parse(text, parse).map(|table| Reparsed {
            table,
            range_parses: 0,
            full_parses: 1,
        });
    }
    let delta = isize::try_from(text.len()).unwrap_or(isize::MAX)
        - isize::try_from(prev.text.len()).unwrap_or(isize::MAX);
    let (start, end) = changed_range(&prev.text, text);
    let items: Vec<usize> = prev
        .elements
        .iter()
        .enumerate()
        .filter(|(_, e)| e.kind == ElementKind::Item)
        .map(|(i, _)| i)
        .collect();
    let before = items.partition_point(|&i| prev.elements[i].range.end < start);
    let touching = items.partition_point(|&i| prev.elements[i].range.start <= end);
    let (selected_start, selected_end) = if before < touching {
        (before, touching)
    } else {
        (before.saturating_sub(1), before)
    };
    let mut first = selected_start.checked_sub(1);
    for (attempt, anchor) in (1..=MAX_RANGE_PARSES).zip(selected_end..) {
        let range_start = first.map_or(0, |f| prev.elements[items[f]].range.start);
        let anchor_element = items.get(anchor).copied();
        let range_end = anchor_element.map_or(text.len(), |ai| {
            prev.elements[ai].range.end.saturating_add_signed(delta)
        });
        let out = parse(&text[range_start..range_end])?;
        if range_start == 0 && anchor_element.is_none() {
            return Ok(Reparsed {
                table: ElementTable::new(text.to_owned(), out),
                range_parses: attempt,
                full_parses: 0,
            });
        }
        let piece = range_table(out, range_start);
        let first_element = first.map(|f| items[f]);
        if !has_error_at_start(&prev, first_element) && fits(&prev, &piece, anchor_element, delta) {
            return Ok(Reparsed {
                table: splice(prev, piece, first_element, anchor_element, delta, text),
                range_parses: attempt,
                full_parses: 0,
            });
        }
        first = first.and_then(|f| f.checked_sub(1));
    }
    full_parse(text, parse).map(|table| Reparsed {
        table,
        range_parses: MAX_RANGE_PARSES,
        full_parses: 1,
    })
}
