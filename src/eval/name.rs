//! The names of types, constructors, and builtins in the values of the evaluator.

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

/// A name that is copied without a copy of its text. The text lives as long as the process, so
/// a name is one pointer and has no count of its uses.
#[derive(Clone, Copy)]
pub(super) struct Name(&'static &'static str);

impl Name {
    /// The name of something that the evaluator itself knows.
    pub(super) const fn of(name: &'static &'static str) -> Self {
        Self(name)
    }

    pub(super) const fn as_str(&self) -> &'static str {
        self.0
    }

    /// The name `text`. Each text is kept once.
    fn interned(text: &str) -> Self {
        let mut names = names();
        if let Some(name) = names.get(text) {
            return *name;
        }
        let kept: &'static str = Box::leak(Box::from(text));
        let name = Self(Box::leak(Box::new(kept)));
        names.insert(kept, name);
        name
    }
}

/// Every name that was made from a text.
fn names() -> MutexGuard<'static, HashMap<&'static str, Name>> {
    static NAMES: OnceLock<Mutex<HashMap<&'static str, Name>>> = OnceLock::new();
    NAMES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// The number of the kept names and the memory that they and their table need.
#[cfg(test)]
#[derive(Debug)]
pub(super) struct Kept {
    pub(super) count: usize,
    pub(super) bytes: usize,
}

#[cfg(test)]
pub(super) fn kept() -> Kept {
    let names = names();
    let texts: usize = names
        .keys()
        // The allocator rounds each allocation up to 16 bytes.
        .map(|text| text.len().next_multiple_of(16) + size_of::<&str>())
        .sum();
    // A table has 8/7 as many slots as its capacity, and a byte beside each of them.
    let slots = names.capacity().div_ceil(7) * 8;
    Kept {
        count: names.len(),
        bytes: texts + slots * (size_of::<(&str, Name)>() + 1),
    }
}

impl std::ops::Deref for Name {
    type Target = str;

    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl AsRef<str> for Name {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl std::borrow::Borrow<str> for Name {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Debug for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), f)
    }
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self.as_str(), f)
    }
}

impl PartialEq for Name {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.0, other.0) || self.as_str() == other.as_str()
    }
}

impl Eq for Name {}

impl PartialOrd for Name {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Name {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.as_str().cmp(other.as_str())
    }
}

impl PartialEq<str> for Name {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == other
    }
}

impl PartialEq<&str> for Name {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == *other
    }
}

impl From<&str> for Name {
    fn from(name: &str) -> Self {
        Self::interned(name)
    }
}

impl From<String> for Name {
    fn from(name: String) -> Self {
        Self::interned(&name)
    }
}

impl From<&Rc<str>> for Name {
    fn from(name: &Rc<str>) -> Self {
        Self::interned(name)
    }
}

impl From<Rc<str>> for Name {
    fn from(name: Rc<str>) -> Self {
        Self::interned(&name)
    }
}

impl From<&String> for Name {
    fn from(name: &String) -> Self {
        Self::interned(name)
    }
}
