use alloc::format;

use crate::error::AsciiNumberFormatError;

pub struct Strings;

impl Strings {
    #[inline]
    pub fn is_empty(value: Option<&str>) -> bool {
        match value {
            None => true,
            Some(s) => s.is_empty(),
        }
    }

    #[inline]
    pub fn parse_int_or_default(
        value: Option<&str>,
        default_value: i32,
    ) -> Result<i32, AsciiNumberFormatError> {
        match value {
            None => Ok(default_value),
            Some(s) => s
                .parse::<i32>()
                .map_err(|e| AsciiNumberFormatError::new(format!("invalid integer '{s}': {e}"))),
        }
    }
}
