//! The late-bound principal cache: no-op until bound, then forwards.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use support::{CountingCache, MAYA};
use wrapt_projects::{LatePrincipalCache, PrincipalCache};

#[test]
fn evictions_before_binding_are_dropped_and_after_binding_forwarded() {
    let late = LatePrincipalCache::new();
    late.evict_user(MAYA);
    late.evict_all();
    let inner = Arc::new(CountingCache::default());
    let clone = late.clone();
    late.bind(inner.clone());
    assert!(inner.users.lock().unwrap().is_empty());
    clone.evict_user(MAYA);
    clone.evict_all();
    assert_eq!(*inner.users.lock().unwrap(), vec![MAYA]);
    assert_eq!(inner.all.load(Ordering::SeqCst), 1);
}
