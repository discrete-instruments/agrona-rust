use core::fmt;

#[cfg(feature = "alloc")]
use alloc::{format, string::String};

#[cfg(feature = "alloc")]
use crate::error::AgronaError;

/// Store and extract a semantic version packed into a 32-bit integer:
/// bits `16..23` = major, bits `8..15` = minor, bits `0..7` = patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SemanticVersion(pub i32);

impl SemanticVersion {
    /// Packs `major`, `minor`, and `patch` into a 32-bit version integer in `const` contexts,
    /// returning `None` if all three components are zero.
    #[inline]
    pub const fn try_compose(major: u8, minor: u8, patch: u8) -> Option<i32> {
        if major == 0 && minor == 0 && patch == 0 {
            None
        } else {
            Some(((major as i32) << 16) | ((minor as i32) << 8) | (patch as i32))
        }
    }

    #[cfg(feature = "alloc")]
    #[inline]
    pub fn compose(major: u8, minor: u8, patch: u8) -> Result<i32, AgronaError> {
        Self::try_compose(major, minor, patch)
            .ok_or_else(|| AgronaError::InvalidArgument("all parts cannot be zero".into()))
    }

    #[cfg(feature = "alloc")]
    #[inline]
    pub fn new(major: u8, minor: u8, patch: u8) -> Result<Self, AgronaError> {
        Self::compose(major, minor, patch).map(Self)
    }

    #[inline]
    pub const fn major(version: i32) -> u8 {
        ((version >> 16) & 0xFF) as u8
    }

    #[inline]
    pub const fn minor(version: i32) -> u8 {
        ((version >> 8) & 0xFF) as u8
    }

    #[inline]
    pub const fn patch(version: i32) -> u8 {
        (version & 0xFF) as u8
    }

    #[cfg(feature = "alloc")]
    #[inline]
    pub fn format(version: i32) -> String {
        format!(
            "{}.{}.{}",
            Self::major(version),
            Self::minor(version),
            Self::patch(version)
        )
    }
}

impl From<SemanticVersion> for i32 {
    #[inline]
    fn from(v: SemanticVersion) -> Self {
        v.0
    }
}

impl From<i32> for SemanticVersion {
    #[inline]
    fn from(v: i32) -> Self {
        Self(v)
    }
}

impl fmt::Display for SemanticVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}.{}",
            Self::major(self.0),
            Self::minor(self.0),
            Self::patch(self.0)
        )
    }
}
