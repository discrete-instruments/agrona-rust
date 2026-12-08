use alloc::format;
#[cfg(feature = "std")]
use core::hash::Hash;
#[cfg(feature = "std")]
use std::collections::HashMap;

use crate::error::AgronaError;

/// Runtime verification helpers matching `org.agrona.Verify`.
pub struct Verify;

impl Verify {
    #[inline]
    pub fn not_none<'a, T>(val: Option<&'a T>, name: &str) -> Result<&'a T, AgronaError> {
        val.ok_or_else(|| AgronaError::InvalidArgument(format!("{name} must not be null")))
    }

    #[inline]
    pub fn verify_none<T>(val: Option<&T>, name: &str) -> Result<(), AgronaError> {
        if val.is_some() {
            Err(AgronaError::InvalidState(format!("{name} must be null")))
        } else {
            Ok(())
        }
    }

    #[cfg(feature = "std")]
    #[inline]
    pub fn present<'a, K: Eq + Hash + core::fmt::Debug, V>(
        map: &'a HashMap<K, V>,
        key: &K,
        name: &str,
    ) -> Result<&'a V, AgronaError> {
        map.get(key).ok_or_else(|| {
            AgronaError::InvalidState(format!("{name} not found in map for key: {key:?}"))
        })
    }
}
