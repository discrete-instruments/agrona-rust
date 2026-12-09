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
        fn is_prop_ws(ch: char) -> bool {
            matches!(ch, ' ' | '\t' | '\x0c')
        }

        fn unescape_properties(s: &str) -> String {
            let mut out = String::with_capacity(s.len());
            let mut chars = s.chars();
            while let Some(ch) = chars.next() {
                if ch != '\\' {
                    out.push(ch);
                    continue;
                }
                match chars.next() {
                    Some('t') => out.push('\t'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('f') => out.push('\x0c'),
                    Some('u') => {
                        let mut code = 0u32;
                        let mut count = 0;
                        let saved = chars.clone();
                        for _ in 0..4 {
                            if let Some(d) = chars.next().and_then(|c| c.to_digit(16)) {
                                code = (code << 4) | d;
                                count += 1;
                            } else {
                                break;
                            }
                        }
                        if count == 4 {
                            if let Some(decoded) = char::from_u32(code) {
                                out.push(decoded);
                                continue;
                            }
                        }
                        chars = saved;
                        out.push('u');
                    }
                    Some(other) => out.push(other),
                    None => {}
                }
            }
            out
        }

        let mut logical = String::new();
        let mut continuing = false;
        let mut lines = content.lines().peekable();
        while let Some(raw_line) = lines.next() {
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            let trimmed = line.trim_start_matches(is_prop_ws);
            if !continuing {
                if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('!') {
                    continue;
                }
                logical.clear();
            }

            let trailing_bs = trimmed.bytes().rev().take_while(|&b| b == b'\\').count();
            let has_continuation = (trailing_bs & 1) == 1 && lines.peek().is_some();
            if has_continuation {
                logical.push_str(&trimmed[..trimmed.len() - 1]);
                continuing = true;
                continue;
            }
            logical.push_str(trimmed);
            continuing = false;

            // Find first unescaped key/value separator (`=`, `:`, or whitespace).
            let mut sep_idx = None;
            let mut sep_char = '\0';
            let mut escaped = false;
            for (idx, ch) in logical.char_indices() {
                if escaped {
                    escaped = false;
                    continue;
                }
                if ch == '\\' {
                    escaped = true;
                } else if ch == '=' || ch == ':' || is_prop_ws(ch) {
                    sep_idx = Some(idx);
                    sep_char = ch;
                    break;
                }
            }

            let (raw_key, raw_val) = match sep_idx {
                Some(idx) => {
                    let key_part = &logical[..idx];
                    let mut rest = &logical[idx + sep_char.len_utf8()..];
                    rest = rest.trim_start_matches(is_prop_ws);
                    if is_prop_ws(sep_char) {
                        if let Some(after_eq) = rest.strip_prefix(['=', ':']) {
                            rest = after_eq.trim_start_matches(is_prop_ws);
                        }
                    }
                    (key_part, rest)
                }
                None => (logical.as_str(), ""),
            };

            let key = unescape_properties(raw_key);
            if key.is_empty() {
                continue;
            }
            let val = unescape_properties(raw_val);
            if action == PropertyAction::Replace || !props.contains_key(&key) {
                props.insert(key, val);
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
            AgronaError::InvalidArgument(format!("{property_name}: {property_value} overflows i64"))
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
