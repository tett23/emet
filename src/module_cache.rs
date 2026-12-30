//! Keeps the modules that the parser callback of the host gave, so that the entry points
//! of the library that read the same sources parse each source once.
//!
//! Only a module whose parse reported no diagnostic is kept: a diagnostic names the file,
//! and the same source can be read under other names. A module itself depends on nothing
//! but the source and the parser, so engines with different settings can share it. The
//! cache belongs to one registration of a callback and goes away with it (Emet ADR 0180).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::syntax::Module;

/// The total length of the sources whose modules are kept, in bytes.
const MAX_SOURCE_BYTES: usize = 2 << 20;

#[derive(Debug)]
struct Entry {
    module: Arc<Module>,
    last_use: u64,
}

#[derive(Debug, Default)]
struct Entries {
    by_source: HashMap<Box<str>, Entry>,
    source_bytes: usize,
    clock: u64,
}

/// Modules by their source text, up to a total length of the sources.
#[derive(Debug, Default)]
pub(crate) struct ModuleCache(Mutex<Entries>);

impl ModuleCache {
    fn entries(&self) -> MutexGuard<'_, Entries> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn get(&self, source: &str) -> Option<Arc<Module>> {
        let mut entries = self.entries();
        entries.clock += 1;
        let now = entries.clock;
        let entry = entries.by_source.get_mut(source)?;
        entry.last_use = now;
        Some(Arc::clone(&entry.module))
    }

    /// Keeps `module`, and drops the modules that were not used for the longest time when
    /// the sources get too long.
    pub(crate) fn insert(&self, source: &str, module: Arc<Module>) {
        self.insert_within(MAX_SOURCE_BYTES, source, module);
    }

    fn insert_within(&self, limit: usize, source: &str, module: Arc<Module>) {
        if source.len() > limit {
            return;
        }
        let mut entries = self.entries();
        entries.clock += 1;
        let last_use = entries.clock;
        if entries
            .by_source
            .insert(source.into(), Entry { module, last_use })
            .is_none()
        {
            entries.source_bytes += source.len();
        }
        while entries.source_bytes > limit {
            let Some(oldest) = entries
                .by_source
                .iter()
                .min_by_key(|(_, entry)| entry.last_use)
                .map(|(source, _)| source.clone())
            else {
                break;
            };
            entries.by_source.remove(&oldest);
            entries.source_bytes -= oldest.len();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adr0180_i5_kept_sources_stay_within_the_limit() {
        const LIMIT: usize = 10;
        let cache = ModuleCache::default();
        let module = Arc::new(Module::default());
        let insert = |source: &str| {
            cache.insert_within(LIMIT, source, Arc::clone(&module));
            let entries = cache.entries();
            let kept: usize = entries.by_source.keys().map(|source| source.len()).sum();
            assert_eq!(entries.source_bytes, kept);
            assert!(kept <= LIMIT);
        };
        let kept = |source: &str| cache.get(source).is_some();

        insert("");
        insert("aaaa");
        insert("bbbbbb");
        assert!(kept(""), "the empty source is kept");
        assert!(kept("bbbbbb"));
        assert!(kept("aaaa"), "a total of exactly the limit drops nothing");

        insert("c");
        assert!(kept("c"));
        assert!(kept("aaaa"));
        assert!(!kept("bbbbbb"), "one byte more drops the oldest source");

        insert("aaaa");
        assert_eq!(cache.entries().source_bytes, 5, "a source counts once");

        insert("longer than the limit");
        assert!(!kept("longer than the limit"));
        assert!(kept("aaaa"), "a source over the limit drops nothing");
        assert!(kept("c"));
    }
}
