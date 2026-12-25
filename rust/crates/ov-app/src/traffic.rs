//! Privacy-preserving measurements of completed client traffic. Samples contain no
//! prompts, response content, headers or keys. The bounded JSONL log survives restarts;
//! the in-memory window powers `/ops/traffic` and route ordering. A small per-day,
//! per-model rollup (`traffic-daily.jsonl`) keeps week-scale speed and reliability
//! numbers without keeping raw samples that long.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::OpenOptions;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::caller::Caller;

const WINDOW: usize = 256;
const ORDER_WINDOW: usize = 20;
const MIN_ORDER_SAMPLES: usize = 5;
const MAX_LOG_BYTES: u64 = 1_000_000;
/// Closed raw-log files kept beside the current one: `traffic.previous.jsonl` is the
/// newest closed file, `traffic.1.jsonl`..`traffic.6.jsonl` the older generations.
/// Together with the current log this is about 8 MB of raw history, enough for the
/// day-scale rollups to fold before the oldest generation is dropped.
const HISTORY_ROTATE_FILES: usize = 6;
/// Rewritten daily rollup at the latest after this many raw records, and whenever
/// the first record of a new UTC day arrives, so day boundaries stay durable.
const HISTORY_PERSIST_RECORDS: u32 = 200;
/// Daily rollup rows older than this many UTC days are dropped on persist.
const HISTORY_DAYS: u64 = 30;
/// Upper edges in seconds of the TTFT histogram kept per day and model. The last
/// bucket collects everything above the final edge.
const TTFT_EDGES_S: [f64; 9] = [0.25, 0.5, 1.0, 2.0, 4.0, 8.0, 16.0, 32.0, 64.0];
/// Histogram width: one bucket per edge plus the over-final-edge bucket.
const TTFT_BUCKET_COUNT: usize = TTFT_EDGES_S.len() + 1;
/// Transient per-request text used only to estimate repetition at completion.
/// It is never written to traffic.jsonl or exposed by an API.
const REPETITION_SAMPLE_BYTES: usize = 32 * 1024;
const REPETITION_WINDOW_CHARS: usize = 24;
const REPETITION_STEP_CHARS: usize = 6;
const REPETITION_MIN_WINDOWS: usize = 8;
const HIGH_REPETITION_RATIO: f64 = 0.35;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Complete,
    /// The stream ended without `[DONE]`: not a failure, not a completed answer.
    Incomplete,
    HttpError,
    UpstreamError,
    InvalidResponse,
    ClientDisconnected,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TrafficSample {
    pub ts: u64,
    pub requested_model: String,
    pub served_model: String,
    pub provider: Option<String>,
    pub ttft_s: Option<f64>,
    pub total_s: f64,
    pub completion_tokens: Option<u64>,
    pub outcome: Outcome,
    pub status: Option<u16>,
    /// Provider stop reason (stop/length/tool_calls/...); never stores text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    /// Provider-reported hidden/thinking completion tokens when exposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Number of assistant tool calls in this response, derived from indexes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_count: Option<u32>,
    /// Fraction of repeated 24-character shingles in visible output, sampled
    /// every six characters. Computed transiently; source text is never saved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_repeat_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_repeat_ratio: Option<f64>,
    /// The user agent the client sent, when it sent one: who is asking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<String>,
    /// The peer address the router saw for that request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_addr: Option<String>,
}

#[derive(Debug)]
pub struct TrafficStore {
    samples: Mutex<HashMap<String, VecDeque<TrafficSample>>>,
    /// Per UTC day and served model, the rollup that survives raw-log rotation.
    days: Mutex<BTreeMap<(String, String), DayRow>>,
    /// Raw records folded since the last daily rollup rewrite.
    pending: AtomicU32,
    /// The UTC date already covered by the daily file, so the first record of a
    /// new day forces a write and day boundaries are never lost.
    persisted_date: Mutex<String>,
    /// Serialises the whole append (buffer, rotation, write). Two concurrent requests
    /// sharing the file used to interleave and corrupt a line of the JSONL log.
    write: Mutex<()>,
    path: PathBuf,
    daily_path: PathBuf,
}

/// Content-free per-day, per-model aggregates: what a week-scale speed benchmark
/// needs, with no text and small enough to rewrite whole on every persist.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
struct DayRow {
    date: String,
    model: String,
    requests: u64,
    complete: u64,
    client_disconnected: u64,
    /// Sum of every request's wall time, whatever the outcome.
    total_s: f64,
    /// Sum of wall time over completed requests that reported provider tokens;
    /// the denominator of the end-to-end tokens per second.
    token_s: f64,
    tokens: u64,
    reasoning_tokens: u64,
    tool_calls: u64,
    ttft_n: u64,
    ttft_sum: f64,
    /// Histogram over `TTFT_EDGES_S`: bucket `i` counts TTFTs at most `TTFT_EDGES_S[i]`,
    /// the last bucket everything above the final edge.
    ttft_buckets: [u64; TTFT_BUCKET_COUNT],
    /// Highest raw-sample timestamp folded in; older raw samples are already counted.
    until_ts: u64,
}

impl DayRow {
    fn fold(&mut self, sample: &TrafficSample) {
        self.requests += 1;
        if sample.outcome == Outcome::Complete {
            self.complete += 1;
        }
        if sample.outcome == Outcome::ClientDisconnected {
            self.client_disconnected += 1;
        }
        self.total_s += sample.total_s;
        if sample.outcome == Outcome::Complete {
            if let Some(tokens) = sample.completion_tokens {
                self.tokens += tokens;
                self.token_s += sample.total_s;
            }
            self.reasoning_tokens += sample.reasoning_tokens.unwrap_or(0);
        }
        self.tool_calls += u64::from(sample.tool_call_count.unwrap_or(0));
        if let Some(ttft) = sample.ttft_s {
            self.ttft_n += 1;
            self.ttft_sum += ttft;
            let bucket = TTFT_EDGES_S
                .iter()
                .position(|edge| ttft <= *edge)
                .unwrap_or(TTFT_EDGES_S.len());
            self.ttft_buckets[bucket] += 1;
        }
        self.until_ts = self.until_ts.max(sample.ts);
    }

    /// Fold a raw sample only when the row has not counted it yet. A raw sample at
    /// or before `until_ts` is already inside the rollup, so a restart that replays
    /// the raw log over the persisted rollup never double counts.
    fn fold_guarded(&mut self, sample: &TrafficSample) {
        if sample.ts > self.until_ts {
            self.fold(sample);
        }
    }

    fn add(&mut self, other: &DayRow) {
        self.date = other.date.clone();
        self.model = other.model.clone();
        self.requests += other.requests;
        self.complete += other.complete;
        self.client_disconnected += other.client_disconnected;
        self.total_s += other.total_s;
        self.token_s += other.token_s;
        self.tokens += other.tokens;
        self.reasoning_tokens += other.reasoning_tokens;
        self.tool_calls += other.tool_calls;
        self.ttft_n += other.ttft_n;
        self.ttft_sum += other.ttft_sum;
        for (bucket, count) in self.ttft_buckets.iter_mut().zip(other.ttft_buckets) {
            *bucket += count;
        }
        self.until_ts = self.until_ts.max(other.until_ts);
    }

    fn to_json(&self) -> Value {
        let rated = self.requests.saturating_sub(self.client_disconnected);
        json!({
            "model": self.model,
            "requests": self.requests,
            "complete": self.complete,
            "client_disconnected": self.client_disconnected,
            "reliability": if rated == 0 { 0.0 } else { self.complete as f64 / rated as f64 },
            "total_s": self.total_s,
            "completion_tokens": self.tokens,
            "reasoning_tokens": self.reasoning_tokens,
            "tokens_per_s": (self.token_s > 0.0).then_some(self.tokens as f64 / self.token_s),
            "tokens_per_s_basis": "end_to_end_provider_completion_tokens_over_total_request_seconds",
            "ttft_p50_s": bucket_percentile(&self.ttft_buckets, self.ttft_n, 0.50),
            "ttft_p95_s": bucket_percentile(&self.ttft_buckets, self.ttft_n, 0.95),
            "ttft_mean_s": (self.ttft_n > 0).then_some(self.ttft_sum / self.ttft_n as f64),
            "tool_calls": self.tool_calls,
        })
    }
}

/// Percentile from the TTFT histogram, at bucket resolution: the upper edge of the
/// first bucket that reaches the target rank. Coarser than the raw-window percentiles
/// but computable from a week of folded days.
fn bucket_percentile(
    buckets: &[u64; TTFT_BUCKET_COUNT],
    total: u64,
    quantile: f64,
) -> Option<f64> {
    if total == 0 {
        return None;
    }
    let target = (total as f64 * quantile).ceil() as u64;
    let mut cumulative = 0u64;
    for (bucket, count) in buckets.iter().enumerate() {
        cumulative += count;
        if cumulative >= target {
            return Some(TTFT_EDGES_S.get(bucket).copied().unwrap_or(*TTFT_EDGES_S.last().unwrap_or(&64.0)));
        }
    }
    None
}

/// UTC calendar date of a Unix timestamp, `YYYY-MM-DD`. Civil-from-days without a
/// date dependency; leap centuries are irrelevant this side of year 4000.
fn utc_date(ts: u64) -> String {
    let z = (ts / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

impl TrafficStore {
    pub fn load(data_dir: &Path) -> Self {
        // The data directory may not exist on a fresh install; without it every append
        // would fail silently and the measurements would live only in memory.
        let _ = std::fs::create_dir_all(data_dir);
        let path = data_dir.join("traffic.jsonl");
        let daily_path = data_dir.join("traffic-daily.jsonl");
        let mut samples: HashMap<String, VecDeque<TrafficSample>> = HashMap::new();
        for file in raw_log_files(&path) {
            if let Ok(text) = std::fs::read_to_string(&file) {
                for sample in text
                    .lines()
                    .filter_map(|line| serde_json::from_str::<TrafficSample>(line).ok())
                {
                    push_sample(&mut samples, sample);
                }
            }
        }
        // The daily rollup is authoritative for the days it covers; raw samples are
        // folded in only when newer than what a row already counted, so a restart
        // never double counts the overlap between the raw log and the rollup.
        let mut days: BTreeMap<(String, String), DayRow> = BTreeMap::new();
        if let Ok(text) = std::fs::read_to_string(&daily_path) {
            for row in text
                .lines()
                .filter_map(|line| serde_json::from_str::<DayRow>(line).ok())
            {
                days.insert((row.date.clone(), row.model.clone()), row);
            }
        }
        for file in raw_log_files(&path) {
            if let Ok(text) = std::fs::read_to_string(&file) {
                for sample in text
                    .lines()
                    .filter_map(|line| serde_json::from_str::<TrafficSample>(line).ok())
                {
                    days
                        .entry((utc_date(sample.ts), sample.served_model.clone()))
                        .or_default()
                        .fold_guarded(&sample);
                }
            }
        }
        Self {
            samples: Mutex::new(samples),
            days: Mutex::new(days),
            pending: AtomicU32::new(0),
            persisted_date: Mutex::new(String::new()),
            write: Mutex::new(()),
            path,
            daily_path,
        }
    }

    pub fn record(&self, sample: TrafficSample) {
        if sample.served_model.is_empty() {
            return;
        }
        let date = utc_date(sample.ts);
        {
            let mut all = self.samples.lock().unwrap_or_else(PoisonError::into_inner);
            push_sample(&mut all, sample.clone());
        }
        {
            let mut days = self.days.lock().unwrap_or_else(PoisonError::into_inner);
            days.entry((date.clone(), sample.served_model.clone()))
                .or_default()
                .fold(&sample);
        }
        self.append(&sample);
        let pending = self.pending.fetch_add(1, Ordering::Relaxed) + 1;
        let flush = {
            let mut persisted = self
                .persisted_date
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let flush = pending >= HISTORY_PERSIST_RECORDS || *persisted != date;
            *persisted = date;
            flush
        };
        if flush {
            self.persist_days();
        }
    }

    /// Append one line to the JSONL log. The line is built in memory and written with a
    /// single `write_all`, inside a lock that also covers the rotation, so concurrent
    /// requests cannot interleave two lines or rename the file at the same time.
    /// A measurement must never fail a client request: every error is dropped.
    fn append(&self, sample: &TrafficSample) {
        let Ok(mut line) = serde_json::to_vec(sample) else {
            return;
        };
        line.push(b'\n');
        let _guard = self.write.lock().unwrap_or_else(PoisonError::into_inner);
        if std::fs::metadata(&self.path).is_ok_and(|m| m.len() >= MAX_LOG_BYTES) {
            // Shift the closed generations down: 5→6, 4→5, ..., previous→1, then the
            // current log becomes the newest closed file. The oldest is dropped.
            for generation in (1..HISTORY_ROTATE_FILES).rev() {
                let _ = std::fs::rename(
                    self.path.with_file_name(format!("traffic.{generation}.jsonl")),
                    self.path
                        .with_file_name(format!("traffic.{}.jsonl", generation + 1)),
                );
            }
            let _ = std::fs::rename(
                self.path.with_file_name("traffic.previous.jsonl"),
                self.path.with_file_name("traffic.1.jsonl"),
            );
            let _ = std::fs::rename(
                &self.path,
                self.path.with_file_name("traffic.previous.jsonl"),
            );
        }
        let Ok(mut file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        else {
            return;
        };
        let _ = file.write_all(&line);
    }

    /// Reorder only the candidates admitted by the route. Transport reliability comes
    /// first, then median TTFT. Unknown models keep their relative order after measured ones.
    ///
    /// Only samples that say something about the model count: a client closing its
    /// connection is not a model failure, so `ClientDisconnected` leaves both the
    /// numerator and the denominator of the reliability. A model left without enough
    /// usable recent samples is unmeasured, not unreliable.
    pub fn order(&self, mut models: Vec<String>) -> Vec<String> {
        let all = self.samples.lock().unwrap_or_else(PoisonError::into_inner);
        let metric = |model: &String| {
            all.get(model).and_then(|series| {
                let recent: Vec<&TrafficSample> = series
                    .iter()
                    .rev()
                    .take(ORDER_WINDOW)
                    .filter(|sample| sample.outcome != Outcome::ClientDisconnected)
                    .collect();
                (recent.len() >= MIN_ORDER_SAMPLES).then(|| {
                    let complete = recent
                        .iter()
                        .filter(|sample| sample.outcome == Outcome::Complete)
                        .count();
                    let reliability = complete as f64 / recent.len() as f64;
                    let mut ttft: Vec<f64> =
                        recent.iter().filter_map(|sample| sample.ttft_s).collect();
                    let latency = percentile(&mut ttft, 0.50).unwrap_or(f64::INFINITY);
                    (reliability, latency)
                })
            })
        };
        models.sort_by(|a, b| match (metric(a), metric(b)) {
            (Some((ar, at)), Some((br, bt))) => br.total_cmp(&ar).then_with(|| at.total_cmp(&bt)),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        });
        models
    }

    /// Rewrite the daily rollup from the in-memory rows, dropping days past the
    /// retention window. Rows are content-free and small; the whole file is
    /// rewritten because a merge would need per-row tracking for no real gain.
    fn persist_days(&self) {
        self.pending.store(0, Ordering::Relaxed);
        let days = self.days.lock().unwrap_or_else(PoisonError::into_inner);
        if days.is_empty() {
            return;
        }
        let cutoff = utc_date(now_secs().saturating_sub(HISTORY_DAYS * 86_400));
        let mut buffer: Vec<u8> = Vec::new();
        for row in days.values() {
            if row.date.as_str() < cutoff.as_str() {
                continue;
            }
            if let Ok(mut line) = serde_json::to_vec(row) {
                line.push(b'\n');
                buffer.extend_from_slice(&line);
            }
        }
        let _ = std::fs::write(&self.daily_path, &buffer);
    }

    /// Calendar-window aggregates from the daily rollup: today and the last seven
    /// UTC days including today. Week-scale speed numbers, one row per model.
    pub fn history_snapshot(&self) -> Value {
        let now = now_secs();
        let today = utc_date(now);
        let week: HashSet<String> = (0..7)
            .map(|offset| utc_date(now.saturating_sub(offset * 86_400)))
            .collect();
        let days = self.days.lock().unwrap_or_else(PoisonError::into_inner);
        let mut today_rows: BTreeMap<&str, DayRow> = BTreeMap::new();
        let mut week_rows: BTreeMap<&str, DayRow> = BTreeMap::new();
        for ((date, model), row) in days.iter() {
            if date.as_str() == today.as_str() {
                today_rows
                    .entry(model)
                    .or_insert_with(|| DayRow {
                        date: date.clone(),
                        model: model.clone(),
                        ..DayRow::default()
                    })
                    .add(row);
            }
            if week.contains(date) {
                week_rows
                    .entry(model)
                    .or_insert_with(|| DayRow {
                        date: date.clone(),
                        model: model.clone(),
                        ..DayRow::default()
                    })
                    .add(row);
            }
        }
        json!({
            "days_kept": HISTORY_DAYS,
            "today": today_rows.values().map(DayRow::to_json).collect::<Vec<_>>(),
            "week": week_rows.values().map(DayRow::to_json).collect::<Vec<_>>(),
        })
    }

    pub fn snapshot(&self) -> Value {
        let all = self.samples.lock().unwrap_or_else(PoisonError::into_inner);
        let mut models: Vec<_> = all.iter().collect();
        models.sort_by(|a, b| a.0.cmp(b.0));
        let rows: Vec<Value> = models
            .into_iter()
            .map(|(model, series)| {
                let samples: Vec<&TrafficSample> = series.iter().collect();
                let recent: Vec<&TrafficSample> = series.iter().rev().take(ORDER_WINDOW).collect();
                let mut ttft: Vec<f64> = samples.iter().filter_map(|sample| sample.ttft_s).collect();
                let mut total: Vec<f64> = samples.iter().map(|sample| sample.total_s).collect();
                let mut ttft_for_p50 = ttft.clone();
                let complete = count(series, Outcome::Complete);
                // Throughput is measured only on completed requests with a
                // provider-reported completion-token count. It is deliberately
                // end-to-end: tokens / full wall time, including queueing,
                // prefill, reasoning and gaps. It is not decode-only tok/s.
                let tokens: u64 = samples
                    .iter()
                    .filter(|sample| sample.outcome == Outcome::Complete)
                    .filter_map(|sample| sample.completion_tokens)
                    .sum();
                let token_seconds: f64 = samples
                    .iter()
                    .filter(|sample| sample.outcome == Outcome::Complete)
                    .filter(|sample| sample.completion_tokens.is_some())
                    .map(|sample| sample.total_s)
                    .sum();
                let mut recent_ttft: Vec<f64> =
                    recent.iter().filter_map(|sample| sample.ttft_s).collect();
                let mut recent_ttft_for_p50 = recent_ttft.clone();
                let mut recent_total: Vec<f64> =
                    recent.iter().map(|sample| sample.total_s).collect();
                let recent_complete = recent
                    .iter()
                    .filter(|sample| sample.outcome == Outcome::Complete)
                    .count();
                let rated = samples
                    .iter()
                    .filter(|sample| sample.outcome != Outcome::ClientDisconnected)
                    .count();
                let recent_rated = recent
                    .iter()
                    .filter(|sample| sample.outcome != Outcome::ClientDisconnected)
                    .count();
                let reasoning_tokens: u64 = samples
                    .iter()
                    .filter(|sample| sample.outcome == Outcome::Complete)
                    .filter_map(|sample| sample.reasoning_tokens)
                    .sum();
                let recent_reasoning_tokens: u64 = recent
                    .iter()
                    .filter(|sample| sample.outcome == Outcome::Complete)
                    .filter_map(|sample| sample.reasoning_tokens)
                    .sum();
                let tool_calls: u64 = samples
                    .iter()
                    .filter_map(|sample| sample.tool_call_count)
                    .map(u64::from)
                    .sum();
                let recent_tool_calls: u64 = recent
                    .iter()
                    .filter_map(|sample| sample.tool_call_count)
                    .map(u64::from)
                    .sum();
                let tool_call_responses = samples
                    .iter()
                    .filter(|sample| sample.tool_call_count.is_some_and(|n| n > 0))
                    .count();
                let recent_tool_call_responses = recent
                    .iter()
                    .filter(|sample| sample.tool_call_count.is_some_and(|n| n > 0))
                    .count();
                let length_finishes = samples
                    .iter()
                    .filter(|sample| sample.finish_reason.as_deref() == Some("length"))
                    .count();
                let recent_length_finishes = recent
                    .iter()
                    .filter(|sample| sample.finish_reason.as_deref() == Some("length"))
                    .count();
                let max_visible_repeat = samples
                    .iter()
                    .filter_map(|sample| sample.visible_repeat_ratio)
                    .reduce(f64::max);
                let recent_max_visible_repeat = recent
                    .iter()
                    .filter_map(|sample| sample.visible_repeat_ratio)
                    .reduce(f64::max);
                let max_reasoning_repeat = samples
                    .iter()
                    .filter_map(|sample| sample.reasoning_repeat_ratio)
                    .reduce(f64::max);
                let recent_max_reasoning_repeat = recent
                    .iter()
                    .filter_map(|sample| sample.reasoning_repeat_ratio)
                    .reduce(f64::max);
                let high_repetition_responses = samples
                    .iter()
                    .filter(|sample| {
                        sample.visible_repeat_ratio.is_some_and(|r| r >= HIGH_REPETITION_RATIO)
                            || sample
                                .reasoning_repeat_ratio
                                .is_some_and(|r| r >= HIGH_REPETITION_RATIO)
                    })
                    .count();
                let recent_high_repetition_responses = recent
                    .iter()
                    .filter(|sample| {
                        sample.visible_repeat_ratio.is_some_and(|r| r >= HIGH_REPETITION_RATIO)
                            || sample
                                .reasoning_repeat_ratio
                                .is_some_and(|r| r >= HIGH_REPETITION_RATIO)
                    })
                    .count();
                let recent_tokens: u64 = recent
                    .iter()
                    .filter(|sample| sample.outcome == Outcome::Complete)
                    .filter_map(|sample| sample.completion_tokens)
                    .sum();
                let recent_token_seconds: f64 = recent
                    .iter()
                    .filter(|sample| sample.outcome == Outcome::Complete)
                    .filter(|sample| sample.completion_tokens.is_some())
                    .map(|sample| sample.total_s)
                    .sum();
                json!({
                    "model": model,
                    "samples": series.len(),
                    "complete": complete,
                    "incomplete": count(series, Outcome::Incomplete),
                    "http_error": count(series, Outcome::HttpError),
                    "upstream_error": count(series, Outcome::UpstreamError),
                    "invalid_response": count(series, Outcome::InvalidResponse),
                    "client_disconnected": count(series, Outcome::ClientDisconnected),
                    "reliability": if rated == 0 { 0.0 } else { complete as f64 / rated as f64 },
                    "ttft_p50_s": percentile(&mut ttft_for_p50, 0.50),
                    "ttft_p95_s": percentile(&mut ttft, 0.95),
                    "total_p50_s": percentile(&mut total, 0.50),
                    "completion_tokens": tokens,
                    "reasoning_tokens": reasoning_tokens,
                    "tokens_per_s": (token_seconds > 0.0).then_some(tokens as f64 / token_seconds),
                    "tokens_per_s_basis": "end_to_end_provider_completion_tokens_over_total_request_seconds",
                    "tool_call_responses": tool_call_responses,
                    "tool_calls": tool_calls,
                    "length_finishes": length_finishes,
                    "max_visible_repeat_ratio": max_visible_repeat,
                    "max_reasoning_repeat_ratio": max_reasoning_repeat,
                    "high_repetition_responses": high_repetition_responses,
                    // The latest window reflects the current policy; the full window
                    // still carries the history for p95 and reliability.
                    "recent": {
                        "samples": recent.len(),
                        "reliability": if recent_rated == 0 { 0.0 } else { recent_complete as f64 / recent_rated as f64 },
                        "ttft_p50_s": percentile(&mut recent_ttft_for_p50, 0.50),
                        "ttft_p95_s": percentile(&mut recent_ttft, 0.95),
                        "total_p50_s": percentile(&mut recent_total, 0.50),
                        "tokens_per_s": (recent_token_seconds > 0.0).then_some(recent_tokens as f64 / recent_token_seconds),
                        "reasoning_tokens": recent_reasoning_tokens,
                        "tool_call_responses": recent_tool_call_responses,
                        "tool_calls": recent_tool_calls,
                        "length_finishes": recent_length_finishes,
                        "max_visible_repeat_ratio": recent_max_visible_repeat,
                        "max_reasoning_repeat_ratio": recent_max_reasoning_repeat,
                        "high_repetition_responses": recent_high_repetition_responses,
                    },
                })
            })
            .collect();
        json!({"window_per_model": WINDOW, "order_min_samples": MIN_ORDER_SAMPLES, "models": rows, "history": self.history_snapshot()})
    }
}

/// Raw log files oldest first: the rotated generations, then the newest closed
/// file, then the current log. Reading in this order rebuilds the in-memory
/// window and folds the daily rollup in chronological order.
fn raw_log_files(path: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = (1..=HISTORY_ROTATE_FILES)
        .rev()
        .map(|generation| path.with_file_name(format!("traffic.{generation}.jsonl")))
        .collect();
    files.push(path.with_file_name("traffic.previous.jsonl"));
    files.push(path.to_path_buf());
    files
}

fn push_sample(samples: &mut HashMap<String, VecDeque<TrafficSample>>, sample: TrafficSample) {
    let series = samples.entry(sample.served_model.clone()).or_default();
    if series.len() == WINDOW {
        series.pop_front();
    }
    series.push_back(sample);
}

fn count(series: &VecDeque<TrafficSample>, outcome: Outcome) -> usize {
    series
        .iter()
        .filter(|sample| sample.outcome == outcome)
        .count()
}

fn percentile(values: &mut [f64], quantile: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let rank = (values.len() as f64 * quantile).ceil() as usize;
    values.get(rank.saturating_sub(1)).copied()
}

fn push_sample_text(target: &mut String, piece: &str) {
    for ch in piece.chars() {
        if target.len() + ch.len_utf8() > REPETITION_SAMPLE_BYTES {
            break;
        }
        target.push(ch);
    }
}

/// Exact repeated-shingle ratio after lowercasing and dropping whitespace.
/// A long copy-paste loop approaches 1.0; normal prose/source has mostly
/// distinct windows. It is a diagnostic heuristic, never a hard failure.
fn repetition_ratio(text: &str) -> Option<f64> {
    let chars: Vec<char> = text
        .chars()
        .flat_map(char::to_lowercase)
        .filter(|c| !c.is_whitespace())
        .collect();
    if chars.len() < REPETITION_WINDOW_CHARS {
        return None;
    }
    let mut seen = HashSet::new();
    let mut windows = 0usize;
    let mut repeated = 0usize;
    let mut start = 0usize;
    while start + REPETITION_WINDOW_CHARS <= chars.len() {
        let mut h = DefaultHasher::new();
        chars[start..start + REPETITION_WINDOW_CHARS].hash(&mut h);
        windows += 1;
        if !seen.insert(h.finish()) {
            repeated += 1;
        }
        start += REPETITION_STEP_CHARS;
    }
    (windows >= REPETITION_MIN_WINDOWS).then(|| repeated as f64 / windows as f64)
}

fn has_meaningful_output(value: &Value) -> bool {
    let Some(choices) = value.get("choices").and_then(Value::as_array) else {
        return false;
    };
    choices.iter().any(|choice| {
        let Some(output) = choice.get("delta").or_else(|| choice.get("message")) else {
            return false;
        };
        let text_started = ["content", "reasoning_content", "reasoning", "refusal"]
            .iter()
            .any(|key| match output.get(*key) {
                Some(Value::String(s)) => !s.is_empty(),
                Some(Value::Array(a)) => !a.is_empty(),
                _ => false,
            });
        let tool_started = output
            .get("tool_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
            || output
                .get("function_call")
                .is_some_and(|call| call.is_object() && !call.as_object().is_some_and(|o| o.is_empty()));
        text_started || tool_started
    })
}

/// One observation per client request. Dropping an unfinished body is evidence of a
/// disconnected client, not a successful response.
#[derive(Debug)]
pub struct Observation {
    store: Arc<TrafficStore>,
    caller: Caller,
    requested_model: String,
    served_model: Option<String>,
    provider: Option<String>,
    started: Instant,
    ttft_s: Option<f64>,
    completion_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    finish_reason: Option<String>,
    tool_slots: u32,
    visible_sample: String,
    reasoning_sample: String,
    finished: bool,
}

impl Observation {
    pub fn new(store: &Arc<TrafficStore>, requested_model: &str, caller: Caller) -> Self {
        Self {
            store: store.clone(),
            caller,
            requested_model: requested_model.to_string(),
            served_model: None,
            provider: None,
            started: Instant::now(),
            ttft_s: None,
            completion_tokens: None,
            reasoning_tokens: None,
            finish_reason: None,
            tool_slots: 0,
            visible_sample: String::new(),
            reasoning_sample: String::new(),
            finished: false,
        }
    }

    pub fn served(&mut self, model: &str, provider: Option<&str>, first_frame_ready: bool) {
        self.served_model = Some(model.to_string());
        self.provider = provider.map(str::to_string);
        if first_frame_ready {
            self.mark_ttft();
        }
    }

    pub fn mark_ttft(&mut self) {
        if self.ttft_s.is_none() {
            self.ttft_s = Some(self.started.elapsed().as_secs_f64());
        }
    }

    pub fn on_json(&mut self, value: &Value) {
        let usage = value.get("usage");
        let tokens = usage
            .and_then(|u| u.get("completion_tokens"))
            .or_else(|| usage.and_then(|u| u.get("output_tokens")))
            .or_else(|| {
                value
                    .get("usageMetadata")
                    .and_then(|u| u.get("candidatesTokenCount"))
            })
            .and_then(Value::as_u64);
        if tokens.is_some() {
            self.completion_tokens = tokens;
        }
        let reasoning = usage
            .and_then(|u| {
                u.get("completion_tokens_details")
                    .and_then(|d| d.get("reasoning_tokens"))
                    .or_else(|| {
                        u.get("output_tokens_details")
                            .and_then(|d| d.get("reasoning_tokens"))
                    })
                    .or_else(|| u.get("reasoning_tokens"))
            })
            .and_then(Value::as_u64);
        if reasoning.is_some() {
            self.reasoning_tokens = reasoning;
        }
        let Some(choices) = value.get("choices").and_then(Value::as_array) else {
            return;
        };
        for choice in choices {
            let output = choice
                .get("delta")
                .or_else(|| choice.get("message"));
            if let Some(content) = output
                .and_then(|o| o.get("content"))
                .and_then(Value::as_str)
            {
                push_sample_text(&mut self.visible_sample, content);
            }
            if let Some(reasoning) = output
                .and_then(|o| {
                    o.get("reasoning_content")
                        .or_else(|| o.get("reasoning"))
                })
                .and_then(Value::as_str)
            {
                push_sample_text(&mut self.reasoning_sample, reasoning);
            }
            if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str)
                && !reason.is_empty()
                && reason.len() <= 32
                && reason
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                self.finish_reason = Some(reason.to_string());
            }
            if let Some(calls) = choice
                .get("message")
                .and_then(|m| m.get("tool_calls"))
                .and_then(Value::as_array)
            {
                self.tool_slots = self.tool_slots.max(calls.len() as u32);
            }
            if let Some(calls) = choice
                .get("delta")
                .and_then(|d| d.get("tool_calls"))
                .and_then(Value::as_array)
            {
                for (position, call) in calls.iter().enumerate() {
                    let slot = call
                        .get("index")
                        .and_then(Value::as_u64)
                        .and_then(|i| u32::try_from(i).ok())
                        .unwrap_or(position as u32);
                    self.tool_slots = self.tool_slots.max(slot.saturating_add(1));
                }
            }
        }
    }

    /// A streaming SSE frame. Role-only/empty deltas do not count as first
    /// token; TTFT starts only when visible content, reasoning, refusal or a
    /// tool call actually appears.
    pub fn on_stream_json(&mut self, value: &Value) {
        if self.ttft_s.is_none() && has_meaningful_output(value) {
            self.mark_ttft();
        }
        self.on_json(value);
    }

    pub fn complete(&mut self) {
        self.finish_with(Outcome::Complete, None);
    }

    /// End the observation once, with the outcome the transport actually showed.
    pub fn finish(&mut self, outcome: Outcome) {
        self.finish_with(outcome, None);
    }

    pub fn fail(&mut self, outcome: Outcome, status: Option<u16>) {
        self.finish_with(outcome, status);
    }

    fn finish_with(&mut self, outcome: Outcome, status: Option<u16>) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.record(outcome, status);
    }

    fn record(&self, outcome: Outcome, status: Option<u16>) {
        let Some(served_model) = self.served_model.clone() else {
            return;
        };
        self.store.record(TrafficSample {
            ts: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |duration| duration.as_secs()),
            requested_model: self.requested_model.clone(),
            served_model,
            provider: self.provider.clone(),
            ttft_s: self.ttft_s,
            total_s: self.started.elapsed().as_secs_f64(),
            completion_tokens: self.completion_tokens,
            outcome,
            status,
            finish_reason: self.finish_reason.clone(),
            reasoning_tokens: self.reasoning_tokens,
            tool_call_count: (self.tool_slots > 0).then_some(self.tool_slots),
            visible_repeat_ratio: repetition_ratio(&self.visible_sample),
            reasoning_repeat_ratio: repetition_ratio(&self.reasoning_sample),
            client: self.caller.user_agent.clone(),
            client_addr: self.caller.peer.map(|peer| peer.to_string()),
        });
    }
}

impl Drop for Observation {
    fn drop(&mut self) {
        if !self.finished {
            self.record(Outcome::ClientDisconnected, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::caller::Peer;
    use axum::http::HeaderMap;

    fn sample(model: &str, ttft: f64, outcome: Outcome) -> TrafficSample {
        TrafficSample {
            ts: 1,
            requested_model: model.into(),
            served_model: model.into(),
            provider: None,
            ttft_s: Some(ttft),
            total_s: ttft + 1.0,
            completion_tokens: Some(10),
            outcome,
            status: None,
            finish_reason: None,
            reasoning_tokens: None,
            tool_call_count: None,
            visible_repeat_ratio: None,
            reasoning_repeat_ratio: None,
            client: None,
            client_addr: None,
        }
    }

    #[test]
    fn five_real_samples_flip_the_order_and_reliability_wins() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrafficStore::load(dir.path());
        for _ in 0..5 {
            store.record(sample("slow/ok", 2.0, Outcome::Complete));
            store.record(sample("fast/flaky", 0.2, Outcome::UpstreamError));
        }
        let models = vec!["unknown/new".into(), "slow/ok".into(), "fast/flaky".into()];
        assert_eq!(
            store.order(models),
            ["slow/ok", "fast/flaky", "unknown/new"]
        );
        for _ in 0..5 {
            store.record(sample("fast/flaky", 0.2, Outcome::Complete));
        }
        let models = vec!["slow/ok".into(), "fast/flaky".into()];
        assert_eq!(store.order(models), ["slow/ok", "fast/flaky"]);
    }

    #[test]
    fn samples_survive_restart_and_api_reports_percentiles() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = TrafficStore::load(dir.path());
            for i in 1..=5 {
                store.record(sample("vendor/model", i as f64, Outcome::Complete));
            }
        }
        let store = TrafficStore::load(dir.path());
        let snapshot = store.snapshot();
        assert_eq!(snapshot["models"][0]["samples"], 5);
        assert_eq!(snapshot["models"][0]["ttft_p50_s"], 3.0);
        assert_eq!(snapshot["models"][0]["ttft_p95_s"], 5.0);
        assert_eq!(snapshot["models"][0]["completion_tokens"], 50);
    }

    #[test]
    fn snapshot_reports_a_recent_window_next_to_the_full_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrafficStore::load(dir.path());
        for _ in 0..30 {
            store.record(sample("vendor/model", 5.0, Outcome::Complete));
        }
        for _ in 0..20 {
            store.record(sample("vendor/model", 0.5, Outcome::Complete));
        }
        let snapshot = store.snapshot();
        let row = &snapshot["models"][0];
        assert_eq!(row["samples"], 50);
        assert_eq!(row["ttft_p50_s"], 5.0);
        assert_eq!(row["recent"]["samples"], 20);
        assert_eq!(row["recent"]["ttft_p50_s"], 0.5);
        assert_eq!(row["recent"]["total_p50_s"], 1.5);
        assert_eq!(row["recent"]["reliability"], 1.0);
        assert_eq!(row["recent"]["tokens_per_s"], json!(10.0 / 1.5));
    }

    #[test]
    fn throughput_uses_provider_tokens_from_completed_requests_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrafficStore::load(dir.path());
        // Complete: 10 provider tokens over 2.0 s wall time = 5 tok/s E2E.
        store.record(sample("vendor/model", 1.0, Outcome::Complete));
        // A failed attempt may carry partial usage; it must not inflate speed.
        let mut failed = sample("vendor/model", 0.1, Outcome::UpstreamError);
        failed.completion_tokens = Some(100);
        failed.total_s = 1.0;
        store.record(failed);
        let snapshot = store.snapshot();
        let row = &snapshot["models"][0];
        assert_eq!(row["samples"], 2);
        assert_eq!(row["completion_tokens"], 10);
        assert_eq!(row["tokens_per_s"], json!(5.0));
        assert_eq!(row["recent"]["tokens_per_s"], json!(5.0));
        assert_eq!(
            row["tokens_per_s_basis"],
            "end_to_end_provider_completion_tokens_over_total_request_seconds"
        );
    }

    #[test]
    fn traffic_records_content_free_loop_diagnostics() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrafficStore::load(dir.path()));
        let mut observation = Observation::new(&store, "openvidia", Caller::default());
        observation.served("vendor/model", None, false);
        let repeated = "private repeated text ".repeat(40);
        observation.on_json(&json!({
            "choices": [{"delta": {"content": repeated}}],
            "usage": {
                "completion_tokens": 20,
                "completion_tokens_details": {"reasoning_tokens": 12}
            }
        }));
        observation.on_json(&json!({
            "choices": [{"delta": {"tool_calls": [{"index": 0}, {"index": 1}]}}]
        }));
        // The same tool slot arriving again is still one call, not two more.
        observation.on_json(&json!({
            "choices": [{"delta": {"tool_calls": [{"index": 1}]}, "finish_reason": "length"}]
        }));
        observation.complete();

        let text = std::fs::read_to_string(dir.path().join("traffic.jsonl")).unwrap();
        assert!(!text.contains("private repeated text"));
        let sample: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(sample["finish_reason"], "length");
        assert_eq!(sample["reasoning_tokens"], 12);
        assert_eq!(sample["tool_call_count"], 2);
        assert!(
            sample["visible_repeat_ratio"].as_f64().unwrap() > 0.8,
            "repeated paragraph must be detected"
        );
        let row = &store.snapshot()["models"][0];
        assert_eq!(row["length_finishes"], 1);
        assert_eq!(row["reasoning_tokens"], 12);
        assert_eq!(row["tool_calls"], 2);
        assert_eq!(row["tool_call_responses"], 1);
        assert_eq!(row["recent"]["length_finishes"], 1);
        assert_eq!(row["high_repetition_responses"], 1);
        assert!(row["max_visible_repeat_ratio"].as_f64().unwrap() > 0.8);
    }

    #[test]
    fn streaming_ttft_ignores_role_only_and_empty_deltas() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrafficStore::load(dir.path()));
        let mut observation = Observation::new(&store, "openvidia", Caller::default());
        observation.served("vendor/model", None, false);
        for empty in [
            json!({"choices": [{"delta": {"role": "assistant", "content": ""}}]}),
            json!({"choices": [{"delta": {"reasoning_content": "", "content": null}}]}),
            json!({"choices": [{"delta": {"tool_calls": []}}]}),
        ] {
            observation.on_stream_json(&empty);
            assert!(observation.ttft_s.is_none(), "empty delta counted: {empty}");
        }
        observation.on_stream_json(&json!({
            "choices": [{"delta": {"reasoning_content": "first real reasoning token"}}]
        }));
        assert!(observation.ttft_s.is_some());

        let mut tool = Observation::new(&store, "openvidia", Caller::default());
        tool.served("vendor/model", None, false);
        tool.on_stream_json(&json!({
            "choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "read_file", "arguments": ""}}]}}]
        }));
        assert!(tool.ttft_s.is_some());
    }

    #[test]
    fn client_disconnects_do_not_lower_snapshot_reliability() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrafficStore::load(dir.path());
        store.record(sample("vendor/model", 0.4, Outcome::Complete));
        store.record(sample("vendor/model", 0.2, Outcome::ClientDisconnected));
        let row = &store.snapshot()["models"][0];
        assert_eq!(row["samples"], 2);
        assert_eq!(row["client_disconnected"], 1);
        assert_eq!(row["reliability"], 1.0);
        assert_eq!(row["recent"]["reliability"], 1.0);
    }

    #[test]
    fn dropped_observation_is_not_a_success() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrafficStore::load(dir.path()));
        let mut observation = Observation::new(&store, "alias", Caller::default());
        observation.served("vendor/model", None, false);
        drop(observation);
        assert_eq!(store.snapshot()["models"][0]["client_disconnected"], 1);
        assert_eq!(store.snapshot()["models"][0]["complete"], 0);
    }

    #[test]
    fn requested_and_served_models_are_separate_in_the_log() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrafficStore::load(dir.path()));
        let mut observation = Observation::new(&store, "openvidia", Caller::default());
        observation.served("vendor/model", None, false);
        observation.complete();
        let text = std::fs::read_to_string(dir.path().join("traffic.jsonl")).unwrap();
        let sample: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(sample["requested_model"], "openvidia");
        assert_eq!(sample["served_model"], "vendor/model");
    }

    #[test]
    fn the_jsonl_row_names_the_client_that_asked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrafficStore::load(dir.path()));
        let caller = Caller::new(
            &HeaderMap::from_iter([(
                axum::http::header::USER_AGENT,
                "opencode/2.5.1".parse().unwrap(),
            )]),
            Peer(Some("127.0.0.1:51234".parse().unwrap())),
        );
        let mut observation = Observation::new(&store, "openvidia", caller);
        observation.served("vendor/model", None, false);
        observation.complete();
        let text = std::fs::read_to_string(dir.path().join("traffic.jsonl")).unwrap();
        let sample: Value = serde_json::from_str(text.trim()).unwrap();
        assert_eq!(sample["client"], "opencode/2.5.1");
        assert_eq!(sample["client_addr"], "127.0.0.1:51234");
    }

    #[test]
    fn an_unidentified_request_leaves_the_client_fields_out() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrafficStore::load(dir.path()));
        let mut observation = Observation::new(&store, "openvidia", Caller::default());
        observation.served("vendor/model", None, false);
        observation.complete();
        let text = std::fs::read_to_string(dir.path().join("traffic.jsonl")).unwrap();
        let sample: Value = serde_json::from_str(text.trim()).unwrap();
        assert!(sample.get("client").is_none());
        assert!(sample.get("client_addr").is_none());
    }

    #[test]
    fn a_missing_data_directory_is_created_before_persisting() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("not").join("yet");
        let store = TrafficStore::load(&nested);
        store.record(sample("vendor/model", 1.0, Outcome::Complete));
        let lines = std::fs::read_to_string(nested.join("traffic.jsonl")).unwrap();
        assert_eq!(lines.lines().count(), 1);
    }

    #[test]
    fn concurrent_records_leave_every_line_of_the_log_parseable() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(TrafficStore::load(dir.path()));
        let writers: Vec<_> = (0..2)
            .map(|_| {
                let store = store.clone();
                std::thread::spawn(move || {
                    for _ in 0..200 {
                        store.record(sample("vendor/model", 1.0, Outcome::Complete));
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().unwrap();
        }
        let text = std::fs::read_to_string(dir.path().join("traffic.jsonl")).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 400);
        for line in lines {
            serde_json::from_str::<TrafficSample>(line).unwrap();
        }
    }

    #[test]
    fn client_disconnects_do_not_demote_a_healthy_model_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrafficStore::load(dir.path());
        for _ in 0..5 {
            store.record(sample("healthy/model", 1.0, Outcome::Complete));
        }
        for _ in 0..20 {
            store.record(sample("dropped/model", 0.1, Outcome::ClientDisconnected));
        }
        let ranked = store.order(vec![
            "dropped/model".into(),
            "never/seen".into(),
            "healthy/model".into(),
        ]);
        assert_eq!(ranked, ["healthy/model", "dropped/model", "never/seen"]);
        // A series of only client disconnects carries no measurement, exactly like a model
        // never seen: neither one is pushed above the other.
        assert_eq!(
            store.order(vec!["dropped/model".into(), "never/seen".into()]),
            ["dropped/model", "never/seen"]
        );
        assert_eq!(
            store.order(vec!["never/seen".into(), "dropped/model".into()]),
            ["never/seen", "dropped/model"]
        );
    }

    #[test]
    fn client_disconnects_are_not_counted_against_reliability_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrafficStore::load(dir.path());
        // 6 complete answers against 12 dropped clients: the model is reliable and fast.
        for _ in 0..6 {
            store.record(sample("vendor/fast", 0.2, Outcome::Complete));
        }
        for _ in 0..12 {
            store.record(sample("vendor/fast", 0.1, Outcome::ClientDisconnected));
        }
        for _ in 0..5 {
            store.record(sample("vendor/slow", 1.0, Outcome::Complete));
        }
        assert_eq!(
            store.order(vec!["vendor/slow".into(), "vendor/fast".into()]),
            ["vendor/fast", "vendor/slow"]
        );
    }

    #[test]
    fn utc_dates_come_out_right_across_leap_days() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_704_067_200), "2024-01-01");
        assert_eq!(utc_date(1_709_164_800), "2024-02-29");
        assert_eq!(utc_date(1_767_225_600), "2026-01-01");
    }

    #[test]
    fn ttft_percentiles_from_buckets_reach_the_right_bucket() {
        let mut row = DayRow::default();
        for ttft in [0.1, 0.3, 3.0] {
            let mut one = sample("vendor/model", ttft, Outcome::Complete);
            one.ts = 1;
            row.fold(&one);
        }
        assert_eq!(row.ttft_n, 3);
        // Rank 2 of 3 lands in the 0.5 s bucket, rank 3 in the 8 s bucket.
        assert_eq!(row.to_json()["ttft_p50_s"], json!(0.5));
        assert_eq!(row.to_json()["ttft_p95_s"], json!(8.0));
        let mean = row.to_json()["ttft_mean_s"].as_f64().unwrap();
        assert!((mean - 3.4 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn history_splits_today_from_yesterday_inside_the_week() {
        let dir = tempfile::tempdir().unwrap();
        let store = TrafficStore::load(dir.path());
        let now = now_secs();
        let mut yesterday = sample("vendor/fast", 1.0, Outcome::Complete);
        yesterday.ts = now.saturating_sub(86_400);
        store.record(yesterday);
        let mut today = sample("vendor/fast", 1.0, Outcome::Complete);
        today.ts = now;
        for _ in 0..3 {
            store.record(today.clone());
        }
        let history = &store.snapshot()["history"];
        assert_eq!(history["today"][0]["requests"], 3);
        assert_eq!(history["today"][0]["completion_tokens"], 30);
        assert_eq!(history["today"][0]["tokens_per_s"], json!(5.0));
        // Both days are inside the rolling week; today is also in it.
        assert_eq!(history["week"][0]["requests"], 4);
        let yesterday_only = utc_date(now.saturating_sub(9 * 86_400));
        assert!(!history["week"].to_string().contains(&yesterday_only));
    }

    #[test]
    fn a_reload_keeps_the_daily_rollup_without_double_counting() {
        let dir = tempfile::tempdir().unwrap();
        let now = now_secs();
        {
            let store = TrafficStore::load(dir.path());
            let mut one = sample("vendor/model", 1.0, Outcome::Complete);
            one.ts = now;
            for _ in 0..205 {
                store.record(one.clone());
            }
        }
        // The rollup persisted at record 200; the raw log replays 205 samples that
        // must all be skipped, not folded a second time.
        let store = TrafficStore::load(dir.path());
        let history = &store.snapshot()["history"];
        assert_eq!(history["today"][0]["requests"], 200);
        assert_eq!(history["week"][0]["requests"], 200);
    }

    #[test]
    fn rotation_keeps_several_generations_and_the_rollup_stays_exact() {
        let dir = tempfile::tempdir().unwrap();
        let now = now_secs();
        let store = TrafficStore::load(dir.path());
        let mut one = sample("vendor/model-with-a-long-name-".repeat(8).as_str(), 1.0, Outcome::Complete);
        one.ts = now;
        // ~500 bytes per line: two rotations at 1 MB, 4800 records total.
        for _ in 0..4800 {
            store.record(one.clone());
        }
        assert!(dir.path().join("traffic.previous.jsonl").exists());
        assert!(dir.path().join("traffic.1.jsonl").exists());
        drop(store);
        let reloaded = TrafficStore::load(dir.path());
        let history = &reloaded.snapshot()["history"];
        assert_eq!(history["today"][0]["requests"], 4800);
        assert_eq!(history["today"][0]["completion_tokens"], 48_000);
    }
}
