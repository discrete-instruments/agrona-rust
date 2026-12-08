use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;

use crate::ascii_encoding::AsciiEncoding;
use crate::error::AgronaError;
use crate::io_util::IoUtil;

/// Action to take when loading properties that already exist in a map.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropertyAction {
    Replace,
    Preserve,
}

/// System, platform, size/duration parsing, and property loading utilities matching
/// `org.agrona.SystemUtil`.
pub struct SystemUtil;

impl SystemUtil {
    pub const PID_NOT_FOUND: i64 = 0;
    pub const NULL_PROPERTY_VALUE: &'static str = "@null";

    #[inline]
    pub fn os_name() -> &'static str {
        std::env::consts::OS
    }

    #[inline]
    pub fn os_arch() -> &'static str {
        std::env::consts::ARCH
    }

    #[inline]
    pub fn is_windows() -> bool {
        cfg!(target_os = "windows")
    }

    #[inline]
    pub fn is_linux() -> bool {
        cfg!(target_os = "linux")
    }

    #[inline]
    pub fn is_mac() -> bool {
        cfg!(target_os = "macos")
    }

    #[inline]
    pub fn is_freebsd() -> bool {
        cfg!(target_os = "freebsd")
    }

    #[inline]
    pub fn is_unix() -> bool {
        cfg!(unix)
    }

    #[inline]
    pub fn is_x64_arch() -> bool {
        matches!(std::env::consts::ARCH, "x86_64" | "amd64" | "x64")
    }

    #[inline]
    pub fn get_pid() -> i64 {
        std::process::id() as i64
    }

    #[inline]
    pub fn tmp_dir_name() -> String {
        IoUtil::tmp_dir_name()
    }

    pub fn get_property(name: &str) -> Option<String> {
        match std::env::var(name) {
            Ok(v) if v != Self::NULL_PROPERTY_VALUE => Some(v),
            _ => None,
        }
    }

    pub fn get_property_or(name: &str, default_value: &str) -> Option<String> {
        match std::env::var(name) {
            Ok(v) if v == Self::NULL_PROPERTY_VALUE => None,
            Ok(v) => Some(v),
            Err(_) => {
                if default_value == Self::NULL_PROPERTY_VALUE {
                    None
                } else {
                    Some(default_value.to_string())
                }
            }
        }
    }

    /// Loads `.properties` key/value pairs from `path` into `props`.
    pub fn load_properties_file(
        path: &Path,
        action: PropertyAction,
        props: &mut HashMap<String, String>,
    ) -> io::Result<()> {
        let content = fs::read_to_string(path)?;
        Self::parse_properties_str(&content, action, props);
        Ok(())
    }

    /// Loads multiple `.properties` files in order, ignoring missing/unreadable files as Java
    /// `SystemUtil.loadPropertiesFiles` does.
    pub fn load_properties_files(
        paths: &[&Path],
        action: PropertyAction,
        props: &mut HashMap<String, String>,
    ) {
        for path in paths {
            let _ = Self::load_properties_file(path, action, props);
        }
    }

    pub fn parse_properties_str(
        content: &str,
        action: PropertyAction,
        props: &mut HashMap<String, String>,
    ) {
        for raw_line in content.lines() {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with('!') {
                continue;
            }
            let sep = line.find(['=', ':']);
            let (key, val) = match sep {
                Some(idx) => (line[..idx].trim(), line[idx + 1..].trim()),
                None => (line, ""),
            };
            if key.is_empty() {
                continue;
            }
            if action == PropertyAction::Replace || !props.contains_key(key) {
                props.insert(key.to_string(), val.to_string());
            }
        }
    }

    /// Parses a binary byte size string (`k`/`m`/`g` 1024-based suffixes, case-insensitive).
    ///
    /// Rejects negative numbers, empty strings, invalid suffixes, and overflow.
    pub fn parse_size(property_name: &str, property_value: &str) -> Result<i64, AgronaError> {
        let bytes = property_value.as_bytes();
        if bytes.is_empty() {
            return Err(AgronaError::InvalidArgument(format!(
                "empty size for {property_name}"
            )));
        }
        if bytes[0] == b'-' {
            return Err(AgronaError::InvalidArgument(format!(
                "{property_name} cannot be negative: {property_value}"
            )));
        }
        let last = bytes[bytes.len() - 1];
        if AsciiEncoding::is_digit(last) {
            return AsciiEncoding::parse_long_ascii(bytes).map_err(AgronaError::from);
        }

        let multiplier: i64 = match last {
            b'k' | b'K' => 1024,
            b'm' | b'M' => 1024 * 1024,
            b'g' | b'G' => 1024 * 1024 * 1024,
            _ => {
                return Err(AgronaError::InvalidArgument(format!(
                    "{property_name}: {property_value} invalid suffix"
                )));
            }
        };

        let prefix = &bytes[..bytes.len() - 1];
        let val = AsciiEncoding::parse_long_ascii(prefix)?;
        val.checked_mul(multiplier).ok_or_else(|| {
            AgronaError::InvalidArgument(format!(
                "{property_name}: {property_value} overflows i64"
            ))
        })
    }

    pub fn parse_size_i32(property_name: &str, property_value: &str) -> Result<i32, AgronaError> {
        let size = Self::parse_size(property_name, property_value)?;
        i32::try_from(size).map_err(|_| {
            AgronaError::InvalidArgument(format!(
                "{property_name}: {property_value} exceeds i32::MAX"
            ))
        })
    }

    /// Formats a non-negative byte size using exact `g`, `m`, `k` binary units (`0 -> "0"`).
    pub fn format_size(size: i64) -> Result<String, AgronaError> {
        if size < 0 {
            return Err(AgronaError::InvalidArgument(format!(
                "size cannot be negative: {size}"
            )));
        }
        const K: i64 = 1024;
        const M: i64 = K * 1024;
        const G: i64 = M * 1024;

        if size >= G && size % G == 0 {
            Ok(format!("{}g", size / G))
        } else if size >= M && size % M == 0 {
            Ok(format!("{}m", size / M))
        } else if size >= K && size % K == 0 {
            Ok(format!("{}k", size / K))
        } else {
            Ok(size.to_string())
        }
    }

    /// Parses a duration string (`ns`, `us`, `ms`, `s` case-insensitive, or raw digits in ns).
    ///
    /// Matches Java `TimeUnit.toNanos` saturation to `i64::MAX` on unit-multiply overflow.
    pub fn parse_duration(property_name: &str, property_value: &str) -> Result<i64, AgronaError> {
        let bytes = property_value.as_bytes();
        if bytes.is_empty() {
            return Err(AgronaError::InvalidArgument(format!(
                "empty duration for {property_name}"
            )));
        }
        if bytes[0] == b'-' {
            return Err(AgronaError::InvalidArgument(format!(
                "{property_name} cannot be negative: {property_value}"
            )));
        }
        let last = bytes[bytes.len() - 1];
        if AsciiEncoding::is_digit(last) {
            return AsciiEncoding::parse_long_ascii(bytes).map_err(AgronaError::from);
        }

        if bytes.len() < 2 || (last != b's' && last != b'S') {
            return Err(AgronaError::InvalidArgument(format!(
                "{property_name}: {property_value} invalid duration suffix"
            )));
        }

        let prev = bytes[bytes.len() - 2];
        let (prefix_len, multiplier): (usize, i64) = match prev {
            b'n' | b'N' => (bytes.len() - 2, 1),
            b'u' | b'U' => (bytes.len() - 2, 1_000),
            b'm' | b'M' => (bytes.len() - 2, 1_000_000),
            b's' | b'S' => (bytes.len() - 2, 1_000_000_000),
            c if AsciiEncoding::is_digit(c) => (bytes.len() - 1, 1_000_000_000),
            _ => {
                return Err(AgronaError::InvalidArgument(format!(
                    "{property_name}: {property_value} invalid duration unit"
                )));
            }
        };

        let val = AsciiEncoding::parse_long_ascii(&bytes[..prefix_len])?;
        Ok(val.saturating_mul(multiplier))
    }

    /// Formats a non-negative duration in nanoseconds using exact `s`, `ms`, `us`, or `ns`
    /// (`0 -> "0ns"`).
    pub fn format_duration(duration_ns: i64) -> Result<String, AgronaError> {
        if duration_ns < 0 {
            return Err(AgronaError::InvalidArgument(format!(
                "duration_ns cannot be negative: {duration_ns}"
            )));
        }
        const US: i64 = 1_000;
        const MS: i64 = 1_000_000;
        const S: i64 = 1_000_000_000;

        if duration_ns >= S && duration_ns % S == 0 {
            Ok(format!("{}s", duration_ns / S))
        } else if duration_ns >= MS && duration_ns % MS == 0 {
            Ok(format!("{}ms", duration_ns / MS))
        } else if duration_ns >= US && duration_ns % US == 0 {
            Ok(format!("{}us", duration_ns / US))
        } else {
            Ok(format!("{duration_ns}ns"))
        }
    }
}
