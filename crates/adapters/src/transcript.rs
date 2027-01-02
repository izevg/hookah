//! Reads the active model identifier from a session transcript JSONL file.
//!
//! Some harnesses (such as Claude Code on `PostToolUse` and `Stop`) omit `model` from the hook
//! stdin payload but include `transcript_path`. Assistant records in that JSONL file carry the
//! exact model that produced each turn, so scanning backwards from the end of the file yields the
//! current model even after a mid-session model switch. Everything fails open: missing,
//! unreadable, or malformed files return `None`.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

/// Bytes read per backward chunk. Large enough to cover most recent turns in one read.
const CHUNK_BYTES: u64 = 65_536;
/// Upper bound on total bytes searched for records from the tail of a transcript.
///
/// When the scan stops at this budget with a candidate record at the start of the scanned tail,
/// one additional preceding byte is read solely to verify that the candidate starts on a line
/// boundary; that lookbehind byte is not searched for records.
const MAX_SCAN_BYTES: u64 = 2 * 1024 * 1024;
/// Placeholder Claude Code writes on synthetic local messages rather than a real LLM turn.
const SYNTHETIC_MODEL: &str = "<synthetic>";
/// Raw ASCII key marker used to skip non-model spans before UTF-8 decoding and JSON parsing.
const MODEL_KEY_MARKER: &[u8] = b"\"model\"";

/// The most recent real model record found in a transcript JSONL file, along with its end byte
/// offset and optional entry timestamp so callers can tell whether a newer real model turn was
/// appended after a mid-session model switch (ignoring trailing `user` or `<synthetic>` entries).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TranscriptModel {
    /// Trimmed model identifier from the latest real model entry.
    pub model: String,
    /// Byte offset immediately after the matching line (before its trailing `\n`, if any).
    pub end_offset: u64,
    /// Parsed RFC 3339 entry timestamp in Unix milliseconds, if present on the JSON record.
    pub timestamp_ms: Option<u128>,
}

/// Result of inspecting a transcript file for its latest real model record.
///
/// Distinguishes a readable transcript that has no real model records yet (`Empty`) from a
/// missing or unreadable transcript (`Unreadable`), so callers do not snapshot `offset = 0` when
/// the file could not be inspected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptRead {
    /// Found a real model record at `TranscriptModel::end_offset`.
    Found(TranscriptModel),
    /// The file was readable, but contained no real model records within the scanned tail.
    Empty,
    /// The file did not exist or could not be opened/read.
    Unreadable,
}

/// Returns the most recent model identifier recorded in the JSONL transcript at `path`.
pub fn latest_model(path: &Path) -> Option<String> {
    latest_model_entry(path).map(|entry| entry.model)
}

/// Returns the most recent real model entry recorded in the JSONL transcript at `path`.
pub fn latest_model_entry(path: &Path) -> Option<TranscriptModel> {
    match latest_model_state(path) {
        TranscriptRead::Found(entry) => Some(entry),
        TranscriptRead::Empty | TranscriptRead::Unreadable => None,
    }
}

/// Inspects `path` for its latest real model entry, preserving the distinction between a readable
/// empty transcript and an unreadable/missing file.
pub fn latest_model_state(path: &Path) -> TranscriptRead {
    match scan_transcript(path) {
        Ok(Some(entry)) => TranscriptRead::Found(entry),
        Ok(None) => TranscriptRead::Empty,
        Err(_) => TranscriptRead::Unreadable,
    }
}

fn scan_transcript(path: &Path) -> std::io::Result<Option<TranscriptModel>> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let scan_start = len.saturating_sub(MAX_SCAN_BYTES);
    let chunk_bytes = usize::try_from(CHUNK_BYTES).map_err(std::io::Error::other)?;
    let mut pending = PendingLine::new();

    for last in (scan_start..len).rev().step_by(chunk_bytes) {
        let end = last.saturating_add(1);
        let start = end.saturating_sub(CHUNK_BYTES).max(scan_start);
        let take = usize::try_from(end - start).map_err(std::io::Error::other)?;
        let mut chunk = vec![0u8; take];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut chunk)?;
        if let Some(entry) = pending.scan_chunk(chunk, start, end)? {
            return Ok(Some(entry));
        }
        if start == 0 {
            return Ok(None);
        }
    }

    if !pending.is_empty()
        && let Some(entry) = pending.inspect_with_prefix(&[])
    {
        // Validate that the cutoff starts a line. This byte is not searched for records.
        let mut prev = [0u8; 1];
        file.seek(SeekFrom::Start(scan_start - 1))?;
        file.read_exact(&mut prev)?;
        return Ok((prev[0] == b'\n').then_some(entry));
    }
    Ok(None)
}

/// Accumulates suffix chunks of a single line crossing backward chunk boundaries without
/// quadratic copying. Chunks are stored newest-first and assembled at most once on inspection.
struct PendingLine {
    chunks: Vec<Vec<u8>>,
    end_offset: u64,
}

impl PendingLine {
    fn new() -> Self {
        Self {
            chunks: Vec::new(),
            end_offset: 0,
        }
    }

    fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    fn push(&mut self, chunk: Vec<u8>, chunk_end_offset: u64) {
        if self.chunks.is_empty() {
            self.end_offset = chunk_end_offset;
        }
        self.chunks.push(chunk);
    }

    fn clear(&mut self) {
        self.chunks.clear();
        self.end_offset = 0;
    }

    fn scan_chunk(
        &mut self,
        mut chunk: Vec<u8>,
        start: u64,
        end: u64,
    ) -> std::io::Result<Option<TranscriptModel>> {
        let Some(first_nl) = chunk.iter().position(|&b| b == b'\n') else {
            return Ok(self.scan_without_newline(chunk, start, end));
        };
        let complete_end = if self.is_empty() {
            chunk.len()
        } else {
            let last_nl = chunk.iter().rposition(|&b| b == b'\n').unwrap_or(first_nl);
            if let Some(entry) = self.inspect_with_prefix(&chunk[last_nl.saturating_add(1)..]) {
                return Ok(Some(entry));
            }
            self.clear();
            last_nl
        };
        if start == 0 {
            return Ok(scan_lines_reverse(&chunk[..complete_end], 0));
        }
        let complete_start = first_nl.saturating_add(1);
        if let Some(complete) = chunk.get(complete_start..complete_end) {
            let offset = u64::try_from(complete_start).map_err(std::io::Error::other)?;
            if let Some(entry) = scan_lines_reverse(complete, start.saturating_add(offset)) {
                return Ok(Some(entry));
            }
        }
        if first_nl != 0 {
            let offset = u64::try_from(first_nl).map_err(std::io::Error::other)?;
            chunk.truncate(first_nl);
            self.push(chunk, start.saturating_add(offset));
        }
        Ok(None)
    }

    fn scan_without_newline(
        &mut self,
        chunk: Vec<u8>,
        start: u64,
        end: u64,
    ) -> Option<TranscriptModel> {
        if start != 0 {
            self.push(chunk, end);
            None
        } else if self.is_empty() {
            inspect_line(&chunk, end)
        } else {
            self.inspect_with_prefix(&chunk)
        }
    }

    fn inspect_with_prefix(&self, prefix: &[u8]) -> Option<TranscriptModel> {
        if let [chunk] = self.chunks.as_slice()
            && prefix.is_empty()
        {
            return inspect_line(chunk, self.end_offset);
        }
        let total_len = std::iter::once(prefix.len())
            .chain(self.chunks.iter().map(Vec::len))
            .sum();
        let mut assembled = Vec::with_capacity(total_len);
        assembled.extend_from_slice(prefix);
        for chunk in self.chunks.iter().rev() {
            assembled.extend_from_slice(chunk);
        }
        inspect_line(&assembled, self.end_offset)
    }
}

fn scan_lines_reverse(bytes: &[u8], base_offset: u64) -> Option<TranscriptModel> {
    let mut end = bytes.len();
    for line_bytes in bytes.rsplit(|&b| b == b'\n') {
        let end_u64 = u64::try_from(end).ok()?;
        if let Some(entry) = inspect_line(line_bytes, base_offset.saturating_add(end_u64)) {
            return Some(entry);
        }
        end = end.saturating_sub(line_bytes.len() + 1);
    }
    None
}

fn inspect_line(line_bytes: &[u8], end_offset: u64) -> Option<TranscriptModel> {
    if !contains_model_marker(line_bytes) {
        return None;
    }
    let text = String::from_utf8_lossy(line_bytes);
    let trimmed = text.trim();
    let (model, timestamp_ms) = model_from_line(trimmed)?;
    Some(TranscriptModel {
        model,
        end_offset,
        timestamp_ms,
    })
}

/// Raw ASCII byte prefilter equivalent to `String::from_utf8_lossy(bytes).contains("\"model\"")`.
fn contains_model_marker(haystack: &[u8]) -> bool {
    haystack
        .windows(MODEL_KEY_MARKER.len())
        .any(|window| window == MODEL_KEY_MARKER)
}

fn model_from_line(line: &str) -> Option<(String, Option<u128>)> {
    let value: Value = serde_json::from_str(line).ok()?;
    let candidate = match value.get("type").and_then(Value::as_str) {
        Some("assistant") => value
            .get("message")
            .and_then(|m| m.get("model"))
            .and_then(Value::as_str)
            .or_else(|| value.get("model").and_then(Value::as_str)),
        Some("turn_context") => value
            .get("payload")
            .and_then(|p| p.get("model"))
            .and_then(Value::as_str),
        _ => None,
    }?;
    let trimmed = candidate.trim();
    if trimmed.is_empty() || trimmed == SYNTHETIC_MODEL {
        return None;
    }
    let timestamp_ms = value
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_ms);
    Some((trimmed.to_owned(), timestamp_ms))
}

/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.fff](Z|+HH:MM|-HH:MM)`) into Unix
/// milliseconds. Returns `None` for any unexpected format.
fn parse_rfc3339_ms(raw: &str) -> Option<u128> {
    let bytes = raw.trim().as_bytes();
    let (clock, suffix) = bytes.split_at_checked(19)?;
    let seconds = timestamp_seconds(clock)?;
    let (millis, zone) = timestamp_fraction(suffix)?;
    let offset_secs = timestamp_offset(zone)?;
    let total_ms = seconds
        .checked_sub(offset_secs)?
        .checked_mul(1_000)?
        .checked_add(millis)?;
    u128::try_from(total_ms).ok()
}

fn timestamp_seconds(bytes: &[u8]) -> Option<i64> {
    let separators = [(4, b'-'), (7, b'-'), (13, b':'), (16, b':')];
    if !separators
        .into_iter()
        .all(|(index, byte)| bytes[index] == byte)
        || !matches!(bytes[10], b'T' | b't' | b' ')
    {
        return None;
    }
    let year: i64 = std::str::from_utf8(&bytes[0..4]).ok()?.parse().ok()?;
    let month: u32 = std::str::from_utf8(&bytes[5..7]).ok()?.parse().ok()?;
    let day: u32 = std::str::from_utf8(&bytes[8..10]).ok()?.parse().ok()?;
    let hour: u32 = std::str::from_utf8(&bytes[11..13]).ok()?.parse().ok()?;
    let min: u32 = std::str::from_utf8(&bytes[14..16]).ok()?.parse().ok()?;
    let sec: u32 = std::str::from_utf8(&bytes[17..19]).ok()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }

    let days = days_from_civil(year, month, day);
    days.checked_mul(86_400)?
        .checked_add(i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec))
}

fn timestamp_fraction(bytes: &[u8]) -> Option<(i64, &[u8])> {
    let Some(rest) = bytes.strip_prefix(b".") else {
        return Some((0, bytes));
    };
    let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let millis = rest[..digits]
        .iter()
        .zip([100i64, 10, 1])
        .map(|(&digit, scale)| i64::from(digit - b'0') * scale)
        .sum();
    Some((millis, &rest[digits..]))
}

fn timestamp_offset(bytes: &[u8]) -> Option<i64> {
    let seconds = match bytes {
        [b'Z' | b'z'] => 0,
        [sign @ (b'+' | b'-'), _, _, b':', _, _] => {
            let oh: i64 = std::str::from_utf8(&bytes[1..3]).ok()?.parse().ok()?;
            let om: i64 = std::str::from_utf8(&bytes[4..6]).ok()?.parse().ok()?;
            if oh > 23 || om > 59 {
                return None;
            }
            let total = oh * 3600 + om * 60;
            if *sign == b'+' { total } else { -total }
        }
        _ => return None,
    };

    Some(seconds)
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    fn temp_file(name: &str, content: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "hookah-transcript-{name}-{}-{}.jsonl",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(&path, content).unwrap();
        path
    }

    #[test]
    fn reads_latest_assistant_model_and_skips_synthetic_entries() {
        let path = temp_file(
            "claude",
            concat!(
                r#"{"type":"user","message":{"role":"user","content":"model: fake"}}"#,
                "\n",
                r#"{"type":"assistant","message":{"model":"claude-sonnet-4-6","content":[]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"model":"claude-opus-4-6","content":[]}}"#,
                "\n",
                r#"{"type":"assistant","message":{"model":"<synthetic>","content":[]}}"#,
                "\n",
                r#"{"type":"user","message":{"role":"user","content":"{\"model\":\"not-this\"}"}}"#,
                "\n",
            ),
        );
        assert_eq!(latest_model(&path).as_deref(), Some("claude-opus-4-6"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn reads_turn_context_model() {
        let path = temp_file(
            "codex",
            concat!(
                r#"{"type":"turn_context","payload":{"model":"gpt-5.3-codex"}}"#,
                "\n",
                r#"{"type":"event_msg","payload":{"text":"hi"}}"#,
                "\n",
            ),
        );
        assert_eq!(latest_model(&path).as_deref(), Some("gpt-5.3-codex"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn handles_multi_chunk_transcripts_and_long_lines() {
        let padding = "x".repeat(80 * 1024);
        let content = format!(
            "{}\n{{\"type\":\"user\",\"text\":\"{padding}\"}}\n",
            r#"{"type":"assistant","message":{"model":"claude-haiku-4-5"}}"#
        );
        let path = temp_file("large", &content);
        assert_eq!(latest_model(&path).as_deref(), Some("claude-haiku-4-5"));
        let _ = fs::remove_file(path);
    }

    #[test]
    fn missing_empty_or_malformed_files_return_none() {
        assert_eq!(
            latest_model(Path::new("/nonexistent/hookah-transcript.jsonl")),
            None
        );
        let empty = temp_file("empty", "");
        assert_eq!(latest_model(&empty), None);
        let _ = fs::remove_file(empty);

        let garbage = temp_file("garbage", "not json\n{\"model\":\"bare\"}\n");
        assert_eq!(latest_model(&garbage), None);
        let _ = fs::remove_file(garbage);
    }

    #[test]
    fn end_offset_stays_stable_when_trailing_non_model_entries_are_appended() {
        let assistant = r#"{"type":"assistant","timestamp":"2026-04-01T12:00:00.500Z","message":{"model":"claude-opus-4-6","content":[]}}"#;
        let path = temp_file("offset", &format!("{assistant}\n"));
        let first = latest_model_entry(&path).unwrap();
        assert_eq!(first.model, "claude-opus-4-6");
        assert_eq!(first.end_offset, assistant.len() as u64);
        assert_eq!(first.timestamp_ms, Some(1_775_044_800_500));

        // Appending user and synthetic entries does not advance the real model entry's offset.
        let mut content = format!("{assistant}\n");
        content.push_str(
            r#"{"type":"user","timestamp":"2026-04-01T12:05:00Z","message":{"role":"user","content":"hi"}}"#,
        );
        content.push('\n');
        content.push_str(
            r#"{"type":"assistant","timestamp":"2026-04-01T12:05:01Z","message":{"model":"<synthetic>","content":[]}}"#,
        );
        content.push('\n');
        fs::write(&path, &content).unwrap();
        let after_non_model = latest_model_entry(&path).unwrap();
        assert_eq!(after_non_model, first);

        // Appending a real assistant entry strictly advances the end offset.
        content.push_str(
            r#"{"type":"assistant","timestamp":"2026-04-01T12:06:00Z","message":{"model":"claude-sonnet-4-6","content":[]}}"#,
        );
        content.push('\n');
        fs::write(&path, &content).unwrap();
        let after_real = latest_model_entry(&path).unwrap();
        assert_eq!(after_real.model, "claude-sonnet-4-6");
        assert!(after_real.end_offset > first.end_offset);

        let _ = fs::remove_file(path);
    }

    #[test]
    fn parses_rfc3339_timestamps_with_utc_and_offsets() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01.25Z"), Some(1_250));
        assert_eq!(parse_rfc3339_ms("1970-01-01T03:00:00+03:00"), Some(0));
        assert_eq!(
            parse_rfc3339_ms("1970-01-01T00:00:00-01:00"),
            Some(3_600_000)
        );
        assert_eq!(parse_rfc3339_ms("not-a-timestamp"), None);
    }

    #[test]
    fn multi_chunk_tail_model_reports_exact_end_offset_and_timestamp() {
        // Arrange
        let prefix = format!(r#"{{"type":"user","text":"{}"}}"#, "a".repeat(70 * 1024));
        let assistant = r#"{"type":"assistant","timestamp":"2026-04-01T12:34:56.500Z","message":{"model":"claude-opus-4-6","content":[]}}"#;
        let trailing = r#"{"type":"user","message":{"role":"user","content":"done"}}"#;
        let content = format!("{prefix}\n{assistant}\n{trailing}\n");
        let path = temp_file("multi-chunk-offset", &content);
        let expected_end_offset = (prefix.len() + 1 + assistant.len()) as u64;

        // Act
        let state = latest_model_state(&path);

        // Assert
        assert_eq!(
            state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: expected_end_offset,
                timestamp_ms: Some(1_775_046_896_500),
            })
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn finds_model_entry_at_exact_max_scan_window_boundary() {
        // Arrange
        const TWO_MIB: usize = 2 * 1024 * 1024;
        let prefix = "{\"type\":\"user\",\"text\":\"older\"}\n";
        let assistant = r#"{"type":"assistant","message":{"model":"claude-opus-4-6"}}"#;
        let tail_prefix = "{\"type\":\"user\",\"text\":\"";
        let tail_suffix = "\"}\n";
        let pad_len = TWO_MIB - (assistant.len() + 1) - tail_prefix.len() - tail_suffix.len();
        let content = format!(
            "{prefix}{assistant}\n{tail_prefix}{}{tail_suffix}",
            "b".repeat(pad_len)
        );
        let path = temp_file("exact-max-scan-boundary", &content);
        let expected_end_offset = (prefix.len() + assistant.len()) as u64;

        // Act
        let state = latest_model_state(&path);

        // Assert
        assert_eq!(
            state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: expected_end_offset,
                timestamp_ms: None,
            })
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn stops_scanning_when_model_entry_precedes_max_scan_window() {
        // Arrange
        const TWO_MIB: usize = 2 * 1024 * 1024;
        let assistant = r#"{"type":"assistant","message":{"model":"claude-opus-4-6"}}"#;
        let pad_len = TWO_MIB + 1024;
        let content = format!(
            "{assistant}\n{{\"type\":\"user\",\"text\":\"{}\"}}\n",
            "c".repeat(pad_len)
        );
        let path = temp_file("beyond-max-scan", &content);

        // Act
        let state = latest_model_state(&path);

        // Assert
        assert_eq!(state, TranscriptRead::Empty);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn latest_model_state_distinguishes_empty_and_unreadable_transcripts() {
        // Arrange
        let empty = temp_file("state-empty", "");
        let missing = Path::new("/nonexistent/hookah-transcript-state.jsonl");

        // Act
        let empty_state = latest_model_state(&empty);
        let missing_state = latest_model_state(missing);

        // Assert
        assert_eq!(empty_state, TranscriptRead::Empty);
        assert_eq!(missing_state, TranscriptRead::Unreadable);
        let _ = fs::remove_file(empty);
    }

    #[test]
    fn parses_rfc3339_timestamps_across_months_minutes_and_offset_boundaries() {
        // Arrange / Act / Assert
        assert_eq!(
            parse_rfc3339_ms("1970-02-01T00:00:00Z"),
            Some(31 * 86_400_000)
        );
        assert_eq!(
            parse_rfc3339_ms("1970-03-01T00:00:00Z"),
            Some(59 * 86_400_000)
        );
        assert_eq!(
            parse_rfc3339_ms("2024-03-01T00:00:00Z"),
            Some(1_709_251_200_000)
        );
        assert_eq!(parse_rfc3339_ms("1970-01-01T23:59:60Z"), Some(86_400_000));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.123456Z"), Some(123));
        assert_eq!(parse_rfc3339_ms("1970-01-01T05:30:00+05:30"), Some(0));
        assert_eq!(parse_rfc3339_ms("1970-01-02T00:00:00+23:59"), Some(60_000));
    }

    #[test]
    fn rejects_malformed_rfc3339_timestamps() {
        // Arrange / Act / Assert
        assert_eq!(parse_rfc3339_ms("1970/01-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01/01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01X00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01T00-00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00-00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-13-01T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-32T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01T24:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:60:00Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:61Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01.25"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00.Z"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Zextra"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-02T00:00:00+01:00extra"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-02T00:00:00+01-00"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-03T00:00:00+24:00"), None);
        assert_eq!(parse_rfc3339_ms("1970-01-02T00:00:00+00:60"), None);
    }

    #[test]
    fn rejects_truncated_line_suffix_at_max_scan_window_boundary() {
        // Arrange
        const TWO_MIB: usize = 2 * 1024 * 1024;
        let prefix_body = r#"{"type":"user","text":"older"}"#;
        let assistant = r#"{"type":"assistant","message":{"model":"claude-opus-4-6"}}"#;
        let tail_prefix = "{\"type\":\"user\",\"text\":\"";
        let tail_suffix = "\"}\n";
        let pad_len = TWO_MIB - (assistant.len() + 1) - tail_prefix.len() - tail_suffix.len();
        let tail = format!("{tail_prefix}{}{tail_suffix}", "b".repeat(pad_len));

        let newline_content = format!("{prefix_body}\n{assistant}\n{tail}");
        let truncated_content = format!("{prefix_body}x{assistant}\n{tail}");
        assert_eq!(newline_content.len(), truncated_content.len());
        let expected_end_offset = (prefix_body.len() + 1 + assistant.len()) as u64;

        let newline_path = temp_file("exact-boundary-newline-twin", &newline_content);
        let truncated_path = temp_file("exact-boundary-truncated-twin", &truncated_content);

        // Act
        let newline_state = latest_model_state(&newline_path);
        let truncated_state = latest_model_state(&truncated_path);

        // Assert
        assert_eq!(
            newline_state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: expected_end_offset,
                timestamp_ms: None,
            })
        );
        assert_eq!(truncated_state, TranscriptRead::Empty);
        let _ = fs::remove_file(newline_path);
        let _ = fs::remove_file(truncated_path);
    }

    #[test]
    fn keeps_later_valid_record_and_offset_when_max_scan_window_starts_mid_line() {
        // Arrange
        const TWO_MIB: usize = 2 * 1024 * 1024;
        let prefix_body = r#"{"type":"user","text":"older"}"#;
        let truncated = r#"{"type":"assistant","message":{"model":"claude-haiku-4-5"}}"#;
        let later = r#"{"type":"assistant","message":{"model":"claude-opus-4-6"}}"#;
        let tail_prefix = "{\"type\":\"user\",\"text\":\"";
        let tail_suffix = "\"}\n";
        let pad_len = TWO_MIB
            - (truncated.len() + 1)
            - (later.len() + 1)
            - tail_prefix.len()
            - tail_suffix.len();
        let content = format!(
            "{prefix_body}x{truncated}\n{later}\n{tail_prefix}{}{tail_suffix}",
            "b".repeat(pad_len)
        );
        let path = temp_file("mid-line-with-later-valid", &content);
        let expected_end_offset =
            (prefix_body.len() + 1 + truncated.len() + 1 + later.len()) as u64;

        // Act
        let state = latest_model_state(&path);

        // Assert
        assert_eq!(
            state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: expected_end_offset,
                timestamp_ms: None,
            })
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn finds_model_in_multi_chunk_oversized_line_with_split_model_key() {
        // Arrange: place `"model"` so it straddles the 64 KiB backward chunk boundary inside a
        // 3-chunk (>128 KiB) assistant record.
        let chunk = CHUNK_BYTES as usize;
        let prefix = "{\"type\":\"user\",\"text\":\"older\"}\n";
        let head_prefix = r#"{"type":"assistant","timestamp":"2026-04-01T12:34:56.500Z","pad":""#;
        let split_before = r#"","message":{"mo"#;
        let split_after = r#"del":"claude-opus-4-6","tail":""#;
        let tail_close = "\"}}\n";
        // Ensure `split_after` + `tail_pad` + `tail_close` equals exactly `chunk` bytes so the
        // first backward read starts right at `del"`, splitting `"model"` across chunks 1 and 2.
        let tail_pad_len = chunk - split_after.len() - tail_close.len();
        let head_pad_len = chunk + 1024;
        let oversized = format!(
            "{head_prefix}{}{split_before}{split_after}{}{tail_close}",
            "a".repeat(head_pad_len),
            "b".repeat(tail_pad_len),
        );
        let content = format!("{prefix}{oversized}");
        let path = temp_file("oversized-split-model-key", &content);
        let expected_end_offset = (content.len() - 1) as u64;

        // Act
        let state = latest_model_state(&path);

        // Assert
        assert_eq!(
            state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: expected_end_offset,
                timestamp_ms: Some(1_775_046_896_500),
            })
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn finds_a_model_at_the_start_of_an_exact_chunk_or_scan_budget() {
        let record = r#"{"type":"assistant","message":{"model":"boundary-model"}}"#;
        let lengths = [CHUNK_BYTES, MAX_SCAN_BYTES];
        let paths = lengths.map(|len| {
            let padding = " ".repeat(len as usize - record.len());
            let contents = format!("{record}{padding}");
            temp_file(&format!("exact-scan-length-{len}"), &contents)
        });

        let states = paths.each_ref().map(|path| latest_model_state(path));

        assert_eq!(
            states,
            lengths.map(|end_offset| TranscriptRead::Found(TranscriptModel {
                model: "boundary-model".to_owned(),
                end_offset,
                timestamp_ms: None,
            }))
        );
        paths.into_iter().for_each(|path| {
            let _ = fs::remove_file(path);
        });
    }

    #[test]
    fn finds_model_in_lf_free_single_and_multi_chunk_transcripts() {
        // Arrange
        let single = r#"{"type":"assistant","message":{"model":"claude-opus-4-6"}}"#;
        let single_path = temp_file("lf-free-single", single);

        let chunk = CHUNK_BYTES as usize;
        let split_before = r#"{"type":"assistant","pad":""#;
        let mid_before = r#"","message":{"mo"#;
        let split_after = r#"del":"claude-sonnet-4-6","tail":""#;
        let tail_close = "\"}}";
        let tail_pad_len = chunk - split_after.len() - tail_close.len();
        let multi = format!(
            "{split_before}{}{mid_before}{split_after}{}{tail_close}",
            "p".repeat(1024),
            "q".repeat(tail_pad_len),
        );
        let multi_path = temp_file("lf-free-multi", &multi);

        // Act
        let single_state = latest_model_state(&single_path);
        let multi_state = latest_model_state(&multi_path);

        // Assert
        assert_eq!(
            single_state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: single.len() as u64,
                timestamp_ms: None,
            })
        );
        assert_eq!(
            multi_state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-sonnet-4-6".to_owned(),
                end_offset: multi.len() as u64,
                timestamp_ms: None,
            })
        );
        let _ = fs::remove_file(single_path);
        let _ = fs::remove_file(multi_path);
    }

    #[test]
    fn finds_model_between_newlines_when_trailing_line_crosses_chunk_boundary() {
        // Arrange: chunk 1 ends inside a non-model line with no trailing LF; chunk 2 contains
        // a prefix partial line, `\n`, the valid assistant line, `\n`, and the crossing line's
        // prefix.
        let chunk = CHUNK_BYTES as usize;
        let earlier = format!("{{\"type\":\"user\",\"text\":\"{}\"}}", "a".repeat(chunk));
        let assistant = r#"{"type":"assistant","message":{"model":"claude-opus-4-6"}}"#;
        let crossing_tail = format!(
            "{{\"type\":\"user\",\"text\":\"{}\"}}",
            "z".repeat(chunk + 512)
        );
        let content = format!("{earlier}\n{assistant}\n{crossing_tail}");
        let path = temp_file("middle-complete-with-crossing-tail", &content);
        let expected_end_offset = (earlier.len() + 1 + assistant.len()) as u64;

        // Act
        let state = latest_model_state(&path);

        // Assert
        assert_eq!(
            state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: expected_end_offset,
                timestamp_ms: None,
            })
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn validates_one_byte_lookbehind_for_multi_chunk_line_at_max_scan_boundary() {
        // Arrange: a >64 KiB assistant line begins at the exact 2 MiB cutoff, paired with a
        // mid-line twin that replaces the preceding `\n` with `x`.
        let max_scan = MAX_SCAN_BYTES as usize;
        let prefix_body = r#"{"type":"user","text":"older"}"#;
        let assistant = format!(
            "{{\"type\":\"assistant\",\"pad\":\"{}\",\"message\":{{\"model\":\"claude-opus-4-6\"}}}}",
            "m".repeat(CHUNK_BYTES as usize + 1024),
        );
        let tail_prefix = "{\"type\":\"user\",\"text\":\"";
        let tail_suffix = "\"}\n";
        let pad_len = max_scan - (assistant.len() + 1) - tail_prefix.len() - tail_suffix.len();
        let tail = format!("{tail_prefix}{}{tail_suffix}", "b".repeat(pad_len));

        let newline_content = format!("{prefix_body}\n{assistant}\n{tail}");
        let truncated_content = format!("{prefix_body}x{assistant}\n{tail}");
        let expected_end_offset = (prefix_body.len() + 1 + assistant.len()) as u64;

        let newline_path = temp_file("multi-chunk-boundary-newline", &newline_content);
        let truncated_path = temp_file("multi-chunk-boundary-truncated", &truncated_content);

        // Act
        let newline_state = latest_model_state(&newline_path);
        let truncated_state = latest_model_state(&truncated_path);

        // Assert
        assert_eq!(
            newline_state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: expected_end_offset,
                timestamp_ms: None,
            })
        );
        assert_eq!(truncated_state, TranscriptRead::Empty);
        let _ = fs::remove_file(newline_path);
        let _ = fs::remove_file(truncated_path);
    }

    #[test]
    fn preserves_utf8_lossy_decoding_for_invalid_bytes() {
        // Arrange
        let mut bytes = Vec::new();
        bytes.extend_from_slice(
            br#"{"type":"assistant","message":{"model":"claude-opus-4-6","text":""#,
        );
        bytes.extend_from_slice(&[0xFF, 0xFE]);
        bytes.extend_from_slice(b"\"}}");
        let expected_end_offset = bytes.len() as u64;
        bytes.push(b'\n');
        bytes.extend_from_slice(b"{\"type\":\"user\",\"text\":\"");
        bytes.extend_from_slice(&[0x80, 0xFF]);
        bytes.extend_from_slice(b"\"}\n");

        let path = temp_file("invalid-utf8", "");
        fs::write(&path, &bytes).unwrap();

        // Act
        let state = latest_model_state(&path);

        // Assert
        assert_eq!(
            state,
            TranscriptRead::Found(TranscriptModel {
                model: "claude-opus-4-6".to_owned(),
                end_offset: expected_end_offset,
                timestamp_ms: None,
            })
        );
        let _ = fs::remove_file(path);
    }

    #[test]
    fn raw_model_prefilter_requires_the_complete_quoted_marker() {
        assert!(contains_model_marker(br#"{"model":"gpt-5"}"#));
        assert!(contains_model_marker(b"\"model\"\xff"));
        assert!(!contains_model_marker(br#"{"model_name":"gpt-5"}"#));
        assert!(!contains_model_marker(br#"{"text":"a model reply"}"#));
        assert!(!contains_model_marker(b"model"));
    }
}
