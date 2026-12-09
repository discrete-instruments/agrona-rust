use core::fmt::Write as _;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use agrona::buffer::{AtomicBuffer, DirectBuffer, PrintBufferUtil, UnsafeBufferRef};
use agrona::concurrent::broadcast::{
    BroadcastBufferDescriptor, RecordDescriptor as BroadcastRecord,
};
use agrona::concurrent::errors::ErrorLogReader;
use agrona::concurrent::ringbuffer::RingBufferDescriptor;
use agrona::concurrent::status::{CounterCharset, CountersReader};
use agrona::concurrent::{EpochClock, SystemEpochClock};
use agrona::{BitUtil, IoUtil, MapMode, MarkFile, SemanticVersion};

const USAGE: &str = "\
agrona-inspect - read-only inspector for Agrona off-heap IPC files

USAGE:
  agrona-inspect <COMMAND> [ARGS]

COMMANDS:
  mark-file <path> [--version-offset 0] [--timestamp-offset 8] [--timeout-ms 5000]
  error-log <path> [--since 0]
  counters <metadata-path> <values-path> [--ascii]
  ring-buffer <path>
  broadcast <path>
  hexdump <path> [--offset 0] [--length 256]
  help
";

/// Runs `agrona-inspect` with the provided UTF-8 CLI arguments (excluding `argv[0]`),
/// returning formatted report text without mutating target files.
pub fn run_args<I, S>(args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    run_os_args(args.into_iter().map(|s| OsString::from(s.as_ref())))
}

/// Runs `agrona-inspect` with OS-native CLI arguments (excluding `argv[0]`),
/// supporting non-UTF-8 file paths while rejecting invalid UTF-8 flags cleanly.
pub fn run_os_args<I>(args: I) -> Result<String, String>
where
    I: IntoIterator<Item = OsString>,
{
    let items: Vec<OsString> = args.into_iter().collect();
    if items.is_empty() {
        return Err(USAGE.to_string());
    }
    let cmd = items[0]
        .to_str()
        .ok_or_else(|| "non-UTF-8 subcommand".to_string())?;
    match cmd {
        "-h" | "--help" | "help" => Ok(USAGE.to_string()),
        "mark-file" => cmd_mark_file(&items[1..]),
        "error-log" => cmd_error_log(&items[1..]),
        "counters" => cmd_counters(&items[1..]),
        "ring-buffer" => cmd_ring_buffer(&items[1..]),
        "broadcast" => cmd_broadcast(&items[1..]),
        "hexdump" => cmd_hexdump(&items[1..]),
        other => Err(format!("unknown subcommand `{other}`\n\n{USAGE}")),
    }
}

fn as_utf8<'a>(arg: &'a OsStr, context: &str) -> Result<&'a str, String> {
    arg.to_str().ok_or_else(|| format!("non-UTF-8 {context}"))
}

fn take_opt_value<'a>(
    args: &'a [OsString],
    idx: &mut usize,
    flag: &str,
) -> Result<&'a str, String> {
    *idx += 1;
    let raw = args
        .get(*idx)
        .ok_or_else(|| format!("missing value for {flag}"))?;
    as_utf8(raw, flag)
}

fn parse_usize(val: &str, name: &str) -> Result<usize, String> {
    val.parse::<usize>()
        .map_err(|e| format!("invalid {name} `{val}`: {e}"))
}

fn parse_i64(val: &str, name: &str) -> Result<i64, String> {
    val.parse::<i64>()
        .map_err(|e| format!("invalid {name} `{val}`: {e}"))
}

fn map_read_only(path: &Path) -> Result<agrona::MappedFile, String> {
    let meta =
        fs::metadata(path).map_err(|e| format!("failed to stat `{}`: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: `{}`", path.display()));
    }
    IoUtil::map_existing_file(path, MapMode::ReadOnly)
        .map_err(|e| format!("failed to map `{}` read-only: {e}", path.display()))
}

fn parse_single_path(args: &[OsString], cmd: &str) -> Result<Option<PathBuf>, String> {
    let mut path: Option<PathBuf> = None;
    let mut end_of_opts = false;
    for raw in args {
        if !end_of_opts {
            if let Some(s) = raw.to_str() {
                if s == "--" {
                    end_of_opts = true;
                    continue;
                }
                if s == "-h" || s == "--help" {
                    return Ok(None);
                }
                if s.starts_with('-') {
                    return Err(format!("unknown flag `{s}`"));
                }
            }
        }
        if path.is_some() {
            return Err(format!(
                "unexpected extra argument `{}`",
                raw.to_string_lossy()
            ));
        }
        path = Some(PathBuf::from(raw));
    }
    let path = path.ok_or_else(|| format!("{cmd} requires a single <path>"))?;
    Ok(Some(path))
}

fn cmd_mark_file(args: &[OsString]) -> Result<String, String> {
    let mut path: Option<PathBuf> = None;
    let mut version_offset = 0usize;
    let mut timestamp_offset = 8usize;
    let mut timeout_ms = 5_000i64;
    let mut end_of_opts = false;

    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        if !end_of_opts {
            if let Some(s) = raw.to_str() {
                match s {
                    "-h" | "--help" => return Ok(USAGE.to_string()),
                    "--" => {
                        end_of_opts = true;
                        i += 1;
                        continue;
                    }
                    "--version-offset" => {
                        let v = take_opt_value(args, &mut i, "--version-offset")?;
                        version_offset = parse_usize(v, "--version-offset")?;
                        i += 1;
                        continue;
                    }
                    "--timestamp-offset" => {
                        let v = take_opt_value(args, &mut i, "--timestamp-offset")?;
                        timestamp_offset = parse_usize(v, "--timestamp-offset")?;
                        i += 1;
                        continue;
                    }
                    "--timeout-ms" => {
                        let v = take_opt_value(args, &mut i, "--timeout-ms")?;
                        timeout_ms = parse_i64(v, "--timeout-ms")?;
                        i += 1;
                        continue;
                    }
                    flag if flag.starts_with('-') => return Err(format!("unknown flag `{flag}`")),
                    _ => {}
                }
            }
        }
        if path.is_some() {
            return Err(format!(
                "unexpected extra argument `{}`",
                raw.to_string_lossy()
            ));
        }
        path = Some(PathBuf::from(raw));
        i += 1;
    }

    let path = path.ok_or("mark-file requires <path>")?;
    let required_end = timestamp_offset
        .checked_add(8)
        .ok_or_else(|| format!("--timestamp-offset={timestamp_offset} + 8 overflows usize"))?;
    let mapped = map_read_only(&path)?;
    if mapped.capacity() < required_end {
        return Err(format!(
            "mark-file `{}` too small: capacity={} < required={required_end}",
            path.display(),
            mapped.capacity()
        ));
    }
    let mf = MarkFile::from_mapped(mapped, version_offset, timestamp_offset)
        .map_err(|e| format!("invalid mark file `{}`: {e}", path.display()))?;

    let version = mf.version_volatile();
    let timestamp = mf.timestamp_volatile();
    let now_ms = SystemEpochClock::INSTANCE.time();
    let (age_str, status) = if timestamp == MarkFile::ACTIVATION_IN_PROGRESS_TIMESTAMP {
        ("n/a".to_string(), "ACTIVATION_IN_PROGRESS")
    } else if timestamp <= 0 {
        ("n/a".to_string(), "INACTIVE")
    } else {
        let age = now_ms.saturating_sub(timestamp);
        let active = age <= timeout_ms && version != 0;
        (age.to_string(), if active { "ACTIVE" } else { "INACTIVE" })
    };

    Ok(format!(
        "mark-file: {}\n\
         version:   {version} ({})\n\
         timestamp: {timestamp}\n\
         now_ms:    {now_ms}\n\
         age_ms:    {age_str}\n\
         status:    {status}\n",
        path.display(),
        SemanticVersion::format(version),
    ))
}

fn cmd_error_log(args: &[OsString]) -> Result<String, String> {
    let mut path: Option<PathBuf> = None;
    let mut since = 0i64;
    let mut end_of_opts = false;

    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        if !end_of_opts {
            if let Some(s) = raw.to_str() {
                match s {
                    "-h" | "--help" => return Ok(USAGE.to_string()),
                    "--" => {
                        end_of_opts = true;
                        i += 1;
                        continue;
                    }
                    "--since" => {
                        let v = take_opt_value(args, &mut i, "--since")?;
                        since = parse_i64(v, "--since")?;
                        i += 1;
                        continue;
                    }
                    flag if flag.starts_with('-') => return Err(format!("unknown flag `{flag}`")),
                    _ => {}
                }
            }
        }
        if path.is_some() {
            return Err(format!(
                "unexpected extra argument `{}`",
                raw.to_string_lossy()
            ));
        }
        path = Some(PathBuf::from(raw));
        i += 1;
    }

    let path = path.ok_or("error-log requires <path>")?;
    let mapped = map_read_only(&path)?;
    let mut out = String::new();
    let has_errors = ErrorLogReader::has_errors(&mapped);
    let _ = writeln!(
        out,
        "error-log: {} (has_errors={has_errors}, since={since})",
        path.display()
    );

    let mut total = 0usize;
    ErrorLogReader::read(&mapped, since, |count, first_ts, last_ts, text| {
        total += 1;
        let trimmed = text.trim_end();
        let _ = writeln!(
            out,
            "[{total}] observations={count} first_ts={first_ts} last_ts={last_ts}\n{trimmed}"
        );
    });
    let _ = writeln!(out, "entries: {total}");
    Ok(out)
}

fn cmd_counters(args: &[OsString]) -> Result<String, String> {
    let mut meta_path: Option<PathBuf> = None;
    let mut values_path: Option<PathBuf> = None;
    let mut charset = CounterCharset::Utf8;
    let mut end_of_opts = false;

    for raw in args {
        if !end_of_opts {
            if let Some(s) = raw.to_str() {
                match s {
                    "-h" | "--help" => return Ok(USAGE.to_string()),
                    "--" => {
                        end_of_opts = true;
                        continue;
                    }
                    "--ascii" => {
                        charset = CounterCharset::Ascii;
                        continue;
                    }
                    flag if flag.starts_with('-') => return Err(format!("unknown flag `{flag}`")),
                    _ => {}
                }
            }
        }
        if meta_path.is_none() {
            meta_path = Some(PathBuf::from(raw));
        } else if values_path.is_none() {
            values_path = Some(PathBuf::from(raw));
        } else {
            return Err(format!(
                "unexpected extra argument `{}`",
                raw.to_string_lossy()
            ));
        }
    }

    let meta_path = meta_path.ok_or("counters requires <metadata-path> <values-path>")?;
    let values_path = values_path.ok_or("counters requires <values-path>")?;

    let meta_mapped = map_read_only(&meta_path)?;
    let values_mapped = map_read_only(&values_path)?;
    let reader = CountersReader::with_charset(meta_mapped, values_mapped, charset)
        .map_err(|e| format!("invalid counters buffers: {e}"))?;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "counters: meta={} values={} capacity={}",
        meta_path.display(),
        values_path.display(),
        reader.capacity()
    );
    let mut count = 0usize;
    reader.for_each_metadata(|id, type_id, key_buf, label| {
        count += 1;
        let value = reader.get_counter_value(id).unwrap_or(0);
        let reg_id = reader.get_counter_registration_id(id).unwrap_or(0);
        let owner_id = reader.get_counter_owner_id(id).unwrap_or(0);
        let ref_id = reader.get_counter_reference_id(id).unwrap_or(0);
        let key_slice = key_buf.as_slice();
        let key_len = key_slice
            .iter()
            .rposition(|&b| b != 0)
            .map_or(0, |pos| pos + 1);
        let _ = write!(
            out,
            "id={id} type={type_id} value={value} reg={reg_id} owner={owner_id} ref={ref_id} label={label:?}"
        );
        if key_len > 0 {
            let _ = write!(out, " key=0x{}", BitUtil::to_hex(&key_slice[..key_len]));
        }
        out.push('\n');
    });
    let _ = writeln!(out, "allocated: {count}");
    Ok(out)
}

fn cmd_ring_buffer(args: &[OsString]) -> Result<String, String> {
    let Some(path) = parse_single_path(args, "ring-buffer")? else {
        return Ok(USAGE.to_string());
    };
    let mapped = map_read_only(&path)?;
    mapped
        .verify_alignment()
        .map_err(|e| format!("ring-buffer `{}` is not aligned: {e}", path.display()))?;
    RingBufferDescriptor::check_capacity(mapped.capacity(), 8)
        .map_err(|e| format!("invalid ring-buffer `{}`: {e}", path.display()))?;
    let data_cap = mapped.capacity() - RingBufferDescriptor::TRAILER_LENGTH;

    let (head, tail) = {
        let mut h1 = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::HEAD_POSITION_OFFSET);
        let mut t = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::TAIL_POSITION_OFFSET);
        for _ in 0..16 {
            let h2 = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::HEAD_POSITION_OFFSET);
            if h1 == h2 {
                break;
            }
            h1 = h2;
            t = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::TAIL_POSITION_OFFSET);
        }
        (h1, t)
    };
    let head_cache =
        mapped.get_i64_volatile(data_cap + RingBufferDescriptor::HEAD_CACHE_POSITION_OFFSET);
    let corr = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::CORRELATION_COUNTER_OFFSET);
    let hb = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::CONSUMER_HEARTBEAT_OFFSET);

    Ok(format!(
        "ring-buffer: {}\n\
         data_capacity:       {data_cap}\n\
         tail:                {tail}\n\
         head_cache:          {head_cache}\n\
         head:                {head}\n\
         buffered_bytes:      {}\n\
         correlation_counter: {corr}\n\
         consumer_heartbeat:  {hb}\n",
        path.display(),
        tail.saturating_sub(head).max(0)
    ))
}

fn cmd_broadcast(args: &[OsString]) -> Result<String, String> {
    let Some(path) = parse_single_path(args, "broadcast")? else {
        return Ok(USAGE.to_string());
    };
    let mapped = map_read_only(&path)?;
    mapped
        .verify_alignment()
        .map_err(|e| format!("broadcast buffer `{}` is not aligned: {e}", path.display()))?;
    let data_cap = mapped
        .capacity()
        .checked_sub(BroadcastBufferDescriptor::TRAILER_LENGTH)
        .ok_or_else(|| {
            format!(
                "buffer too small for broadcast trailer: capacity={}",
                mapped.capacity()
            )
        })?;
    BroadcastBufferDescriptor::check_capacity(data_cap)
        .map_err(|e| format!("invalid broadcast buffer `{}`: {e}", path.display()))?;

    let tail_intent =
        mapped.get_i64_volatile(data_cap + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET);
    let tail = mapped.get_i64_volatile(data_cap + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET);
    let latest =
        mapped.get_i64_volatile(data_cap + BroadcastBufferDescriptor::LATEST_COUNTER_OFFSET);

    let mut latest_info = "none".to_string();
    if tail > 0 && latest >= 0 {
        let rec_off = (latest as usize) & (data_cap - 1);
        if (rec_off & 7) != 0
            || !rec_off
                .checked_add(BroadcastRecord::HEADER_LENGTH)
                .is_some_and(|end| end <= data_cap)
        {
            latest_info = format!("offset={rec_off} (corrupt/unaligned header)");
        } else {
            let rec_len = mapped.get_i32_volatile(BroadcastRecord::length_offset(rec_off));
            let rec_type = mapped.get_i32_volatile(BroadcastRecord::type_offset(rec_off));
            latest_info = format!("offset={rec_off} length={rec_len} type_id={rec_type}");
        }
    }

    Ok(format!(
        "broadcast: {}\n\
         data_capacity: {data_cap}\n\
         tail_intent:   {tail_intent}\n\
         tail:          {tail}\n\
         latest:        {latest} ({latest_info})\n",
        path.display()
    ))
}

fn cmd_hexdump(args: &[OsString]) -> Result<String, String> {
    let mut path: Option<PathBuf> = None;
    let mut offset = 0usize;
    let mut length = 256usize;
    let mut end_of_opts = false;

    let mut i = 0;
    while i < args.len() {
        let raw = &args[i];
        if !end_of_opts {
            if let Some(s) = raw.to_str() {
                match s {
                    "-h" | "--help" => return Ok(USAGE.to_string()),
                    "--" => {
                        end_of_opts = true;
                        i += 1;
                        continue;
                    }
                    "--offset" => {
                        let v = take_opt_value(args, &mut i, "--offset")?;
                        offset = parse_usize(v, "--offset")?;
                        i += 1;
                        continue;
                    }
                    "--length" => {
                        let v = take_opt_value(args, &mut i, "--length")?;
                        length = parse_usize(v, "--length")?;
                        i += 1;
                        continue;
                    }
                    flag if flag.starts_with('-') => return Err(format!("unknown flag `{flag}`")),
                    _ => {}
                }
            }
        }
        if path.is_some() {
            return Err(format!(
                "unexpected extra argument `{}`",
                raw.to_string_lossy()
            ));
        }
        path = Some(PathBuf::from(raw));
        i += 1;
    }

    let path = path.ok_or("hexdump requires <path>")?;
    let mut file =
        File::open(&path).map_err(|e| format!("failed to open `{}`: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat `{}`: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("not a regular file: `{}`", path.display()));
    }
    let file_len = usize::try_from(meta.len())
        .map_err(|_| format!("file too large for usize: `{}`", path.display()))?;
    if offset > file_len {
        return Err(format!(
            "offset={offset} out of bounds for capacity={file_len}"
        ));
    }
    let slice_len = length.min(file_len - offset);
    let mut data = Vec::with_capacity(slice_len);
    if slice_len > 0 {
        file.seek(SeekFrom::Start(offset as u64))
            .map_err(|e| format!("failed to seek `{}`: {e}", path.display()))?;
        let mut reader = file.take(slice_len as u64);
        reader
            .read_to_end(&mut data)
            .map_err(|e| format!("failed to read `{}`: {e}", path.display()))?;
    }
    let actual_len = data.len();
    let mut out = format!(
        "hexdump: {} (offset={offset}, length={actual_len}, capacity={file_len})\n",
        path.display()
    );
    if actual_len > 0 {
        let buf = UnsafeBufferRef::new(&data);
        PrintBufferUtil::append_pretty_hex_dump_range(&mut out, &buf, 0, actual_len);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out)
}
