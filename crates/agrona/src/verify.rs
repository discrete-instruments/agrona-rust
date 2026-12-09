use alloc::format;
#[cfg(feature = "std")]
use core::hash::{BuildHasher, Hash};
#[cfg(feature = "std")]
use std::collections::HashMap;

use crate::error::AgronaError;

/// Runtime verification helpers matching `org.agrona.Verify`.
pub struct Verify;

impl Verify {
    #[inline]
    pub fn not_none<'a, T: ?Sized>(val: Option<&'a T>, name: &str) -> Result<&'a T, AgronaError> {
        val.ok_or_else(|| AgronaError::InvalidArgument(format!("{name} must not be null")))
    }

    #[inline]
    pub fn verify_none<T: ?Sized>(val: Option<&T>, name: &str) -> Result<(), AgronaError> {
        if val.is_some() {
            Err(AgronaError::InvalidState(format!("{name} must be null")))
        } else {
            Ok(())
        }
    }

    #[cfg(feature = "std")]
    #[inline]
    pub fn present<'a, K: Eq + Hash + core::fmt::Debug, V, S: BuildHasher>(
        map: &'a HashMap<K, V, S>,
        key: &K,
        name: &str,
    ) -> Result<&'a V, AgronaError> {
        map.get(key).ok_or_else(|| {
            AgronaError::InvalidState(format!("{name} not found in map for key: {key:?}"))
        })
    }
}
