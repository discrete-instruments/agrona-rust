use core::fmt::Write as _;
use std::path::Path;

use agrona::buffer::{AtomicBuffer, DirectBuffer, PrintBufferUtil};
use agrona::concurrent::broadcast::{BroadcastBufferDescriptor, RecordDescriptor as BroadcastRecord};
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
  help";

/// Runs `agrona-inspect` with the provided CLI arguments (excluding `argv[0]`),
/// returning formatted report text without mutating target files.
pub fn run_args<I, S>(args: I) -> Result<String, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let items: Vec<String> = args.into_iter().map(|s| s.as_ref().to_owned()).collect();
    if items.is_empty() {
        return Err(USAGE.to_string());
    }
    match items[0].as_str() {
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

fn take_opt_value(args: &[String], idx: &mut usize, flag: &str) -> Result<String, String> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| format!("missing value for {flag}"))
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
    IoUtil::map_existing_file(path, MapMode::ReadOnly)
        .map_err(|e| format!("failed to map `{}` read-only: {e}", path.display()))
}

fn cmd_mark_file(args: &[String]) -> Result<String, String> {
    let mut path: Option<String> = None;
    let mut version_offset = 0usize;
    let mut timestamp_offset = 8usize;
    let mut timeout_ms = 5_000i64;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--version-offset" => {
                let v = take_opt_value(args, &mut i, "--version-offset")?;
                version_offset = parse_usize(&v, "--version-offset")?;
            }
            "--timestamp-offset" => {
                let v = take_opt_value(args, &mut i, "--timestamp-offset")?;
                timestamp_offset = parse_usize(&v, "--timestamp-offset")?;
            }
            "--timeout-ms" => {
                let v = take_opt_value(args, &mut i, "--timeout-ms")?;
                timeout_ms = parse_i64(&v, "--timeout-ms")?;
            }
            arg if arg.starts_with('-') => return Err(format!("unknown flag `{arg}`")),
            arg => {
                if path.is_some() {
                    return Err(format!("unexpected extra argument `{arg}`"));
                }
                path = Some(arg.to_owned());
            }
        }
        i += 1;
    }

    let path = path.ok_or("mark-file requires <path>")?;
    let mapped = map_read_only(Path::new(&path))?;
    let mf = MarkFile::from_mapped(mapped, version_offset, timestamp_offset)
        .map_err(|e| format!("invalid mark file `{path}`: {e}"))?;

    let version = mf.version_volatile();
    let timestamp = mf.timestamp_volatile();
    let now_ms = SystemEpochClock::INSTANCE.time();
    let (age_str, status) = if timestamp == MarkFile::ACTIVATION_IN_PROGRESS_TIMESTAMP {
        ("n/a".to_string(), "ACTIVATION_IN_PROGRESS")
    } else if timestamp <= 0 {
        (now_ms.saturating_sub(timestamp).to_string(), "INACTIVE")
    } else {
        let age = now_ms.saturating_sub(timestamp);
        let active = age <= timeout_ms && timestamp > 0 && version != 0;
        (age.to_string(), if active { "ACTIVE" } else { "INACTIVE" })
    };

    Ok(format!(
        "mark-file: {path}\n\
         version:   {version} ({})\n\
         timestamp: {timestamp}\n\
         now_ms:    {now_ms}\n\
         age_ms:    {age_str}\n\
         status:    {status}\n",
        SemanticVersion::format(version),
    ))
}

fn cmd_error_log(args: &[String]) -> Result<String, String> {
    let mut path: Option<String> = None;
    let mut since = 0i64;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--since" => {
                let v = take_opt_value(args, &mut i, "--since")?;
                since = parse_i64(&v, "--since")?;
            }
            arg if arg.starts_with('-') => return Err(format!("unknown flag `{arg}`")),
            arg => {
                if path.is_some() {
                    return Err(format!("unexpected extra argument `{arg}`"));
                }
                path = Some(arg.to_owned());
            }
        }
        i += 1;
    }

    let path = path.ok_or("error-log requires <path>")?;
    let mapped = map_read_only(Path::new(&path))?;
    let mut out = String::new();
    let has_errors = ErrorLogReader::has_errors(&mapped);
    let _ = writeln!(out, "error-log: {path} (has_errors={has_errors}, since={since})");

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

fn cmd_counters(args: &[String]) -> Result<String, String> {
    let mut meta_path: Option<String> = None;
    let mut values_path: Option<String> = None;
    let mut charset = CounterCharset::Utf8;

    for arg in args {
        match arg.as_str() {
            "--ascii" => charset = CounterCharset::Ascii,
            a if a.starts_with('-') => return Err(format!("unknown flag `{a}`")),
            a => {
                if meta_path.is_none() {
                    meta_path = Some(a.to_owned());
                } else if values_path.is_none() {
                    values_path = Some(a.to_owned());
                } else {
                    return Err(format!("unexpected extra argument `{a}`"));
                }
            }
        }
    }

    let meta_path = meta_path.ok_or("counters requires <metadata-path> <values-path>")?;
    let values_path = values_path.ok_or("counters requires <values-path>")?;

    let meta_mapped = map_read_only(Path::new(&meta_path))?;
    let values_mapped = map_read_only(Path::new(&values_path))?;
    let reader = CountersReader::with_charset(meta_mapped, values_mapped, charset)
        .map_err(|e| format!("invalid counters buffers: {e}"))?;

    let mut out = String::new();
    let _ = writeln!(
        out,
        "counters: meta={meta_path} values={values_path} capacity={}",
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

fn cmd_ring_buffer(args: &[String]) -> Result<String, String> {
    if args.len() != 1 || args[0].starts_with('-') {
        return Err("ring-buffer requires a single <path>".to_string());
    }
    let path = &args[0];
    let mapped = map_read_only(Path::new(path))?;
    mapped
        .verify_alignment()
        .map_err(|e| format!("ring-buffer `{path}` is not aligned: {e}"))?;
    if mapped.capacity() < RingBufferDescriptor::TRAILER_LENGTH + 8 {
        return Err(format!(
            "buffer too small for ring-buffer trailer: capacity={}",
            mapped.capacity()
        ));
    }
    let data_cap = mapped.capacity() - RingBufferDescriptor::TRAILER_LENGTH;
    if !BitUtil::is_power_of_two_usize(data_cap) {
        return Err(format!(
            "ring-buffer data capacity must be a power of two: data_capacity={data_cap}"
        ));
    }
    let tail = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::TAIL_POSITION_OFFSET);
    let head_cache =
        mapped.get_i64_volatile(data_cap + RingBufferDescriptor::HEAD_CACHE_POSITION_OFFSET);
    let head = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::HEAD_POSITION_OFFSET);
    let corr = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::CORRELATION_COUNTER_OFFSET);
    let hb = mapped.get_i64_volatile(data_cap + RingBufferDescriptor::CONSUMER_HEARTBEAT_OFFSET);

    Ok(format!(
        "ring-buffer: {path}\n\
         data_capacity:       {data_cap}\n\
         tail:                {tail}\n\
         head_cache:          {head_cache}\n\
         head:                {head}\n\
         buffered_bytes:      {}\n\
         correlation_counter: {corr}\n\
         consumer_heartbeat:  {hb}\n",
        tail.saturating_sub(head)
    ))
}

fn cmd_broadcast(args: &[String]) -> Result<String, String> {
    if args.len() != 1 || args[0].starts_with('-') {
        return Err("broadcast requires a single <path>".to_string());
    }
    let path = &args[0];
    let mapped = map_read_only(Path::new(path))?;
    mapped
        .verify_alignment()
        .map_err(|e| format!("broadcast buffer `{path}` is not aligned: {e}"))?;
    if mapped.capacity() < BroadcastBufferDescriptor::TRAILER_LENGTH + 8 {
        return Err(format!(
            "buffer too small for broadcast trailer: capacity={}",
            mapped.capacity()
        ));
    }
    let data_cap = mapped.capacity() - BroadcastBufferDescriptor::TRAILER_LENGTH;
    BroadcastBufferDescriptor::check_capacity(data_cap)
        .map_err(|e| format!("invalid broadcast buffer `{path}`: {e}"))?;

    let tail_intent =
        mapped.get_i64_volatile(data_cap + BroadcastBufferDescriptor::TAIL_INTENT_COUNTER_OFFSET);
    let tail = mapped.get_i64_volatile(data_cap + BroadcastBufferDescriptor::TAIL_COUNTER_OFFSET);
    let latest =
        mapped.get_i64_volatile(data_cap + BroadcastBufferDescriptor::LATEST_COUNTER_OFFSET);

    let mut latest_info = "none".to_string();
    if latest >= 0 {
        let rec_off = (latest as usize) & (data_cap - 1);
        let rec_len = mapped.get_i32_volatile(BroadcastRecord::length_offset(rec_off));
        let rec_type = mapped.get_i32_volatile(BroadcastRecord::type_offset(rec_off));
        latest_info = format!("offset={rec_off} length={rec_len} type_id={rec_type}");
    }

    Ok(format!(
        "broadcast: {path}\n\
         data_capacity: {data_cap}\n\
         tail_intent:   {tail_intent}\n\
         tail:          {tail}\n\
         latest:        {latest} ({latest_info})\n"
    ))
}

fn cmd_hexdump(args: &[String]) -> Result<String, String> {
    let mut path: Option<String> = None;
    let mut offset = 0usize;
    let mut length = 256usize;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--offset" => {
                let v = take_opt_value(args, &mut i, "--offset")?;
                offset = parse_usize(&v, "--offset")?;
            }
            "--length" => {
                let v = take_opt_value(args, &mut i, "--length")?;
                length = parse_usize(&v, "--length")?;
            }
            arg if arg.starts_with('-') => return Err(format!("unknown flag `{arg}`")),
            arg => {
                if path.is_some() {
                    return Err(format!("unexpected extra argument `{arg}`"));
                }
                path = Some(arg.to_owned());
            }
        }
        i += 1;
    }

    let path = path.ok_or("hexdump requires <path>")?;
    let mapped = map_read_only(Path::new(&path))?;
    if offset > mapped.capacity() {
        return Err(format!(
            "offset={offset} out of bounds for capacity={}",
            mapped.capacity()
        ));
    }
    let slice_len = length.min(mapped.capacity() - offset);
    let mut out = format!(
        "hexdump: {path} (offset={offset}, length={slice_len}, capacity={})\n",
        mapped.capacity()
    );
    if slice_len > 0 {
        PrintBufferUtil::append_pretty_hex_dump_range(&mut out, &mapped, offset, slice_len);
        if !out.ends_with('\n') {
            out.push('\n');
        }
    }
    Ok(out)
}
