//! Synchronized lookups shared by compiler probes and clang-tidy configuration queries.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

pub(crate) struct LookupCache<K, V>(Mutex<BTreeMap<K, V>>);

impl<K, V> Default for LookupCache<K, V> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Ord, V: Clone> LookupCache<K, V> {
    fn entries(&self) -> MutexGuard<'_, BTreeMap<K, V>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn clear(&self) {
        self.entries().clear();
    }

    pub(super) fn get(&self, key: &K) -> Option<V> {
        self.entries().get(key).cloned()
    }

    pub(super) fn insert(&self, key: K, value: V) {
        self.entries().insert(key, value);
    }
}
