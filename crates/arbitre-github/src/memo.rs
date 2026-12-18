//! `memo` of github_session.go: the result of a function per key, computed at most once for each key, also when
//! several threads ask for the same key at once (files are linted in parallel).

use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, OnceLock};

/// A cache of the results of a function by key. Errors are cached too, so that a failing lookup is never repeated.
pub struct Memo<K, V> {
    m: Mutex<HashMap<K, Arc<OnceLock<V>>>>,
}

impl<K, V> Default for Memo<K, V> {
    fn default() -> Self {
        Memo { m: Mutex::new(HashMap::new()) }
    }
}

impl<K: Eq + Hash, V: Clone> Memo<K, V> {
    /// The value of the key, computed with `f` by the first caller. The others wait for it.
    pub fn get(&self, k: K, f: impl FnOnce() -> V) -> V {
        let cell = self.m.lock().unwrap().entry(k).or_default().clone();
        cell.get_or_init(f).clone()
    }

    /// The number of keys asked for.
    pub fn len(&self) -> usize {
        self.m.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
