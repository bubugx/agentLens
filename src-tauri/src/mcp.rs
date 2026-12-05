//! MCP tool usage.
//!
//! MCP usage is computed in memory on request. Only aggregate statistics cross
//! the IPC boundary; no MCP data is persisted. Call/session identifiers and start
//! times exist transiently for pairing and range filtering, never in reports.
use crate::{
    collector::path_is_safe,
    model::{FileEntry, Root},
};
use chrono::DateTime;
use memchr::memmem;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read},
    ops::Range,
    path::{Path, PathBuf},
};

const MAX_LINE: u64 = 16 * 1024 * 1024;
const MAX_CALLS: usize = 20_000;
const MAX_CALL_ID: usize = 512;
const MAX_SUBAGENT_FILES: usize = 200;
// Deliberately private and not serializable: individual calls must never reach
// storage, logs or IPC. The parser releases these after aggregating each session.
#[derive(Clone, PartialEq)]
struct McpCall {
    pub agent: String,
    pub call_id: String,
    pub server: String,
    pub tool: String,
    /// `main` | `subagent`
    pub lane: &'static str,
    /// Unix milliseconds.
    pub start: i64,
    pub duration: Option<i64>,
    /// `ok` | `error` | `unpaired`
    pub status: &'static str,
    pub input_len: u64,
    pub output_len: Option<u64>,
}

#[derive(Clone, Default, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpToolUsage {
    pub agent: String,
    pub server: String,
    pub tool: String,
    pub calls: usize,
    pub errors: usize,
    pub unpaired: usize,
    pub subagent_calls: usize,
    pub sessions: usize,
    pub timed_calls: usize,
    pub avg_duration: i64,
    pub p95_duration: i64,
    pub max_duration: i64,
    pub avg_input_len: u64,
    pub avg_output_len: Option<u64>,
}

#[derive(Clone, Default, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct McpUsageReport {
    /// Unix seconds; calls started before this are excluded.
    pub since: u64,
    pub sessions: usize,
    pub failed_sessions: usize,
    pub partial_sessions: usize,
    pub sessions_with_mcp: usize,
    pub calls: usize,
    pub tools: Vec<McpToolUsage>,
}

/// Only conversation transcripts carry MCP calls. Index and history files share
/// session ids and are skipped; Claude subagent files are merged into their parent.
fn supported(agent: &str, path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let within = |dir: &str| path.components().any(|c| c.as_os_str() == dir);
    match agent {
        "codex" => {
            name.starts_with("rollout-")
                && name.ends_with(".jsonl")
                && (within("sessions") || within("archived_sessions"))
        }
        "claude" => {
            name.ends_with(".jsonl")
                && within("projects")
                && !name.starts_with("agent-")
                && !within("subagents")
        }
        _ => false,
    }
}

pub struct Transcript {
    agent: String,
    id: String,
    path: PathBuf,
    root: PathBuf,
    modified: u64,
    legacy_subagents: Vec<PathBuf>,
}

pub fn transcripts<'a>(
    files: impl Iterator<Item = &'a FileEntry>,
    roots: &[Root],
) -> Vec<Transcript> {
    let roots: HashMap<_, _> = roots.iter().map(|r| (r.id.as_str(), &r.path)).collect();
    let mut legacy = HashMap::<(&Path, &str), Vec<PathBuf>>::new();
    let mut sessions = Vec::new();
    for file in files {
        let (Some(id), Some(root)) = (&file.session_id, roots.get(file.root_id.as_str())) else {
            continue;
        };
        let path = Path::new(&file.path);
        if supported(&file.agent, path) {
            sessions.push(Transcript {
                agent: file.agent.clone(),
                id: id.clone(),
                path: path.into(),
                root: PathBuf::from(root.as_str()),
                modified: file.modified,
                legacy_subagents: Vec::new(),
            });
        } else if file.agent == "claude"
            && path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("agent-") && name.ends_with(".jsonl"))
        {
            // Old Claude versions wrote sidechains beside their main transcript.
            if let Some(parent) = path.parent() {
                legacy.entry((parent, id)).or_default().push(path.into());
            }
        }
    }
    for session in sessions.iter_mut().filter(|s| s.agent == "claude") {
        if let Some(files) = session
            .path
            .parent()
            .and_then(|dir| legacy.get(&(dir, &session.id)))
        {
            session.legacy_subagents.clone_from(files);
        }
    }
    sessions.sort_unstable_by(|a, b| {
        a.agent
            .cmp(&b.agent)
            .then_with(|| a.id.cmp(&b.id))
            .then_with(|| b.modified.cmp(&a.modified))
            .then_with(|| a.path.cmp(&b.path))
    });
    sessions
}

fn parse(session: &Transcript, window: Range<i64>) -> io::Result<Calls> {
    let path = &session.path;
    let mut calls = Calls::new(&session.agent, window);
    let source = open_transcript(path, &session.root)?;
    match session.agent.as_str() {
        "claude" => {
            calls.partial |= each_line(source, |v| claude_line(&mut calls, &v, false))?;
            let (files, incomplete) = claude_subagent_files(session);
            calls.partial |= incomplete;
            for file in files {
                let read = open_transcript(&file, &session.root)
                    .and_then(|source| each_line(source, |v| claude_line(&mut calls, &v, true)));
                calls.partial |= read.unwrap_or(true);
            }
        }
        "codex" => {
            let mut lane = "main";
            calls.partial |= each_line(source, |v| codex_line(&mut calls, &v, &mut lane))?;
        }
        _ => unreachable!("Only supported transcripts are indexed"),
    }
    Ok(calls)
}

/// Re-read discovered transcripts rather than keeping a per-session disk cache.
/// Process one session at a time; only unlinked durations and counters survive
/// into the accumulator. Source errors are exposed as counts, never file paths.
pub fn usage(since: u64, until: u64, sessions: &[Transcript]) -> McpUsageReport {
    let mut aggregate = Aggregate::default();
    let mut failed = 0;
    let mut partial = 0;
    let to_ms = |seconds: u64| i64::try_from(seconds.saturating_mul(1000)).unwrap_or(i64::MAX);
    let window = to_ms(since)..to_ms(until.saturating_add(1));
    for copies in sessions.chunk_by(|a, b| a.agent == b.agent && a.id == b.id) {
        // Archives and live directories can temporarily contain the same session.
        // Use the newest readable copy so archived copies do not hide newer calls.
        let readable = copies
            .iter()
            .find_map(|session| parse(session, window.clone()).ok());
        if let Some(parsed) = readable {
            partial += usize::from(parsed.partial);
            aggregate.add_session(
                parsed
                    .calls
                    .into_iter()
                    .filter(|c| window.contains(&c.start)),
            );
        } else {
            failed += 1;
        }
    }
    let mut report = aggregate.finish(since);
    report.failed_sessions = failed;
    report.partial_sessions = partial;
    report
}

#[derive(Default)]
struct ToolTotals {
    usage: McpToolUsage,
    durations: Vec<i64>,
    input: u64,
    output: u64,
    outputs: u64,
}

#[derive(Default)]
struct Aggregate {
    groups: HashMap<(String, String, String), ToolTotals>,
    sessions: usize,
    sessions_with_mcp: usize,
}

impl Aggregate {
    fn add_session(&mut self, calls: impl Iterator<Item = McpCall>) {
        self.sessions += 1;
        // Only tool keys, never session or call identifiers.
        let mut seen = HashSet::new();
        for c in calls {
            let key = (c.agent, c.server, c.tool);
            let first = seen.insert(key.clone());
            let group = self
                .groups
                .entry(key.clone())
                .or_insert_with(|| ToolTotals {
                    usage: McpToolUsage {
                        agent: key.0,
                        server: key.1,
                        tool: key.2,
                        ..Default::default()
                    },
                    ..Default::default()
                });
            let u = &mut group.usage;
            u.calls += 1;
            u.sessions += usize::from(first);
            u.errors += usize::from(c.status == "error");
            u.unpaired += usize::from(c.status == "unpaired");
            u.subagent_calls += usize::from(c.lane == "subagent");
            if let Some(duration) = c.duration {
                group.durations.push(duration);
            }
            group.input += c.input_len;
            if let Some(output) = c.output_len {
                group.output += output;
                group.outputs += 1;
            }
        }
        self.sessions_with_mcp += usize::from(!seen.is_empty());
    }

    fn finish(self, since: u64) -> McpUsageReport {
        let mut tools: Vec<_> = self
            .groups
            .into_values()
            .map(|mut group| {
                let u = &mut group.usage;
                group.durations.sort_unstable();
                u.timed_calls = group.durations.len();
                if let Some(&max) = group.durations.last() {
                    let sum = group
                        .durations
                        .iter()
                        .map(|&ms| i128::from(ms))
                        .sum::<i128>();
                    u.avg_duration = (sum / u.timed_calls as i128) as i64;
                    u.p95_duration = percentile(&group.durations, 95);
                    u.max_duration = max;
                }
                u.avg_input_len = group.input / u.calls as u64;
                u.avg_output_len = group.output.checked_div(group.outputs);
                group.usage
            })
            .collect();
        tools.sort_by(|a, b| {
            b.calls
                .cmp(&a.calls)
                .then_with(|| a.agent.cmp(&b.agent))
                .then_with(|| a.server.cmp(&b.server))
                .then_with(|| a.tool.cmp(&b.tool))
        });
        McpUsageReport {
            since,
            sessions: self.sessions,
            failed_sessions: 0,
            partial_sessions: 0,
            sessions_with_mcp: self.sessions_with_mcp,
            calls: tools.iter().map(|u| u.calls).sum(),
            tools,
        }
    }
}

/// Nearest-rank percentile over sorted values.
fn percentile(sorted: &[i64], p: usize) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = (p * sorted.len()).div_ceil(100).max(1);
    sorted[rank.min(sorted.len()) - 1]
}

/// Splits `mcp__server__tool` (Claude, Codex) and `mcp:server:tool` names.
pub fn split_name(name: &str) -> Option<(String, String)> {
    let (rest, sep) = if let Some(rest) = name.strip_prefix("mcp__") {
        (rest, "__")
    } else {
        (name.strip_prefix("mcp:")?, ":")
    };
    let (server, tool) = rest.split_once(sep)?;
    Some((label(server)?.into(), label(tool)?.into()))
}

struct Calls {
    agent: String,
    window: Range<i64>,
    calls: Vec<McpCall>,
    index: HashMap<String, usize>,
    partial: bool,
}
impl Calls {
    fn new(agent: &str, window: Range<i64>) -> Self {
        Self {
            agent: agent.into(),
            window,
            calls: vec![],
            index: HashMap::new(),
            partial: false,
        }
    }
    fn start(&mut self, id: &str, name: (String, String), lane: &'static str, ts: i64, input: u64) {
        if id.is_empty() || !self.window.contains(&ts) || self.index.contains_key(id) {
            return;
        }
        if id.len() > MAX_CALL_ID || self.calls.len() >= MAX_CALLS {
            self.partial = true;
            return;
        }
        self.index.insert(id.into(), self.calls.len());
        self.calls.push(McpCall {
            agent: self.agent.clone(),
            call_id: id.into(),
            server: name.0,
            tool: name.1,
            lane,
            start: ts,
            duration: None,
            status: "unpaired",
            input_len: input,
            output_len: None,
        });
    }
    fn get(&mut self, id: &str) -> Option<&mut McpCall> {
        self.index.get(id).map(|&i| &mut self.calls[i])
    }
    fn complete(&mut self, id: &str, ts: i64, output: Option<u64>, error: bool) {
        if let Some(c) = self.get(id) {
            if c.status == "unpaired" {
                c.duration = elapsed_ms(c.start, ts);
                c.output_len = output;
                c.status = if error { "error" } else { "ok" };
            }
        }
    }
}

fn claude_line(calls: &mut Calls, v: &Value, sidechain: bool) {
    let kind = v["type"].as_str().unwrap_or("");
    if !matches!(kind, "user" | "assistant") {
        return;
    }
    let Some(ts) = parse_ts(&v["timestamp"]) else {
        return;
    };
    let lane = if sidechain || v["isSidechain"].as_bool() == Some(true) {
        "subagent"
    } else {
        "main"
    };
    let items = v["message"]["content"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    for item in items {
        match (kind, item["type"].as_str()) {
            ("assistant", Some("tool_use")) => {
                let (Some(id), Some(name)) = (
                    item["id"].as_str(),
                    item["name"].as_str().and_then(split_name),
                ) else {
                    continue;
                };
                calls.start(id, name, lane, ts, value_len(&item["input"]));
            }
            ("user", Some("tool_result")) => {
                if let Some(id) = item["tool_use_id"].as_str() {
                    calls.complete(
                        id,
                        ts,
                        item.get("content")
                            .filter(|v| !v.is_null())
                            .map(content_len),
                        item["is_error"].as_bool() == Some(true),
                    );
                }
            }
            _ => {}
        }
    }
}

fn codex_line(calls: &mut Calls, v: &Value, lane: &mut &'static str) {
    let p = &v["payload"];
    let kind = p["type"].as_str().unwrap_or("");
    if v["type"] == "session_meta" {
        if p["source"].get("subagent").is_some() {
            *lane = "subagent";
        }
        return;
    }
    let Some(ts) = parse_ts(&v["timestamp"]) else {
        return;
    };
    match (v["type"].as_str(), kind) {
        (Some("response_item"), "function_call" | "custom_tool_call") => {
            let (Some(id), Some(name)) = (
                p["call_id"].as_str(),
                p["name"].as_str().and_then(split_name),
            ) else {
                return;
            };
            let input = p
                .get("arguments")
                .filter(|v| !v.is_null())
                .unwrap_or(&p["input"]);
            calls.start(id, name, lane, ts, value_len(input));
        }
        (Some("response_item"), "function_call_output" | "custom_tool_call_output") => {
            let Some(id) = p["call_id"].as_str() else {
                return;
            };
            if calls.index.contains_key(id) {
                let output = &p["output"];
                let encoded = output
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok());
                let result = encoded.as_ref().unwrap_or(output);
                let error = result_error(result)
                    || result["success"].as_bool() == Some(false)
                    || p["success"].as_bool() == Some(false);
                calls.complete(id, ts, size(output), error);
            }
        }
        (Some("event_msg"), "mcp_tool_call_begin" | "mcp_tool_call_end") => {
            let Some(id) = p["call_id"].as_str() else {
                return;
            };
            let inv = &p["invocation"];
            let Some(name) = event_name(inv) else {
                return;
            };
            if kind == "mcp_tool_call_begin" {
                calls.start(id, name, lane, ts, value_len(&inv["arguments"]));
            } else {
                let result = &p["result"];
                let output = result
                    .get("Ok")
                    .or_else(|| result.get("Err"))
                    .unwrap_or(result);
                finish_codex_call(
                    calls,
                    id,
                    name,
                    lane,
                    inv,
                    Ended {
                        at: ts,
                        elapsed: duration_ms(&p["duration"]),
                        output,
                        error: result_error(result),
                        started: None,
                    },
                );
            }
        }
        (Some("event_msg"), "item_started" | "item_completed")
            if p["item"]["type"] == "McpToolCall" =>
        {
            let item = &p["item"];
            let (Some(id), Some(name)) = (item["id"].as_str(), event_name(item)) else {
                return;
            };
            let started = p["started_at_ms"].as_i64().filter(|&ms| ms > 0);
            if kind == "item_started" {
                calls.start(
                    id,
                    name,
                    lane,
                    started.unwrap_or(ts),
                    value_len(&item["arguments"]),
                );
            } else {
                let at = p["completed_at_ms"]
                    .as_i64()
                    .filter(|&ms| ms > 0)
                    .unwrap_or(ts);
                let result = &item["result"];
                let error = result_error(result)
                    || !item["error"].is_null()
                    || matches!(item["status"].as_str(), Some("failed" | "error"));
                let output = if result.is_null() {
                    &item["error"]["message"]
                } else {
                    result
                };
                finish_codex_call(
                    calls,
                    id,
                    name,
                    lane,
                    item,
                    Ended {
                        at,
                        elapsed: duration_ms(&item["duration"])
                            .or_else(|| elapsed_ms(started?, at)),
                        started,
                        output,
                        error,
                    },
                );
            }
        }
        _ => {}
    }
}

fn result_error(result: &Value) -> bool {
    result.get("Err").is_some()
        || [result, &result["Ok"]].into_iter().any(|v| {
            ["isError", "is_error"]
                .into_iter()
                .any(|key| v[key].as_bool() == Some(true))
        })
}

fn duration_ms(value: &Value) -> Option<i64> {
    let secs = value["secs"].as_u64();
    let nanos = value["nanos"].as_u64();
    if secs.is_none() && nanos.is_none() {
        return None;
    }
    i64::try_from(
        secs.unwrap_or(0)
            .checked_mul(1000)?
            .checked_add(nanos.unwrap_or(0) / 1_000_000)?,
    )
    .ok()
}

fn elapsed_ms(start: i64, end: i64) -> Option<i64> {
    end.checked_sub(start).filter(|&elapsed| elapsed >= 0)
}

fn event_name(item: &Value) -> Option<(String, String)> {
    Some((
        label(item["server"].as_str()?)?.into(),
        label(item["tool"].as_str()?)?.into(),
    ))
}

struct Ended<'a> {
    at: i64,
    elapsed: Option<i64>,
    started: Option<i64>,
    output: &'a Value,
    error: bool,
}

/// Dedicated MCP records supply the most precise result and duration.
fn finish_codex_call(
    calls: &mut Calls,
    id: &str,
    name: (String, String),
    lane: &'static str,
    invocation: &Value,
    result: Ended<'_>,
) {
    let estimated_start = result.elapsed.and_then(|ms| result.at.checked_sub(ms));
    let start = result.started.or(estimated_start).unwrap_or(result.at);
    let input = &invocation["arguments"];
    let output = size(result.output);
    let existing_start = calls.get(id).map(|c| c.start);
    if existing_start.is_none() {
        calls.start(id, name.clone(), lane, start, value_len(input));
    }
    if let Some(c) = calls.get(id) {
        (c.server, c.tool) = name;
        if let Some(started) = result.started {
            c.start = started;
        }
        if !input.is_null() {
            c.input_len = value_len(input);
        }
        c.duration = result
            .elapsed
            .or_else(|| elapsed_ms(result.started.or(existing_start)?, result.at))
            .or(c.duration);
        c.output_len = output.or(c.output_len);
        c.status = if result.error { "error" } else { "ok" };
    }
}

fn claude_subagent_files(session: &Transcript) -> (Vec<PathBuf>, bool) {
    let path = &session.path;
    let mut files = session.legacy_subagents.clone();
    let mut partial = false;
    let directory = path.with_extension("").join("subagents");
    match fs::symlink_metadata(&directory) {
        Ok(meta) if meta.is_dir() && path_is_safe(&directory, &session.root) => {
            match fs::read_dir(&directory) {
                Ok(entries) => {
                    for entry in entries {
                        match entry {
                            Ok(entry)
                                if entry.path().extension().is_some_and(|ext| ext == "jsonl") =>
                            {
                                files.push(entry.path());
                            }
                            Err(_) => partial = true,
                            _ => {}
                        }
                    }
                }
                Err(_) => partial = true,
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        _ => partial = true,
    }
    files.sort_unstable();
    files.dedup();
    partial |= files.len() > MAX_SUBAGENT_FILES;
    files.truncate(MAX_SUBAGENT_FILES);
    (files, partial)
}

fn open_transcript(path: &Path, root: &Path) -> io::Result<File> {
    if !path_is_safe(path, root) || !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid transcript path",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid transcript file",
        ));
    }
    Ok(file)
}

/// Read a snapshot of the open file while the Agent may still be appending.
fn each_line(source: File, mut f: impl FnMut(Value)) -> io::Result<bool> {
    let length = source.metadata()?.len();
    let mut reader = BufReader::new(source.take(length));
    let mut buf = Vec::new();
    let mut partial = false;
    loop {
        buf.clear();
        let read = (&mut reader)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut buf)?;
        if read == 0 {
            return Ok(partial);
        }
        let terminated = buf.last() == Some(&b'\n');
        if read as u64 > MAX_LINE {
            if !terminated {
                reader.skip_until(b'\n')?;
            }
            partial = true;
            continue;
        }
        // Skip normal conversation and Codex events unrelated to tool calls.
        if ![
            &b"tool"[..],
            b"function_call",
            b"session_meta",
            b"McpToolCall",
        ]
        .into_iter()
        .any(|needle| memmem::find(&buf, needle).is_some())
        {
            continue;
        }
        match serde_json::from_slice::<Value>(&buf) {
            Ok(value) => f(value),
            // A half-written trailing record is expected in active transcripts.
            Err(e) if !terminated && e.is_eof() => {}
            Err(_) => partial = true,
        }
    }
}

fn value_len(value: &Value) -> u64 {
    match value {
        Value::Null => 0,
        Value::String(s) => s.len() as u64,
        v => v.to_string().len() as u64,
    }
}

fn content_len(value: &Value) -> u64 {
    match value {
        Value::Array(items) => items
            .iter()
            .map(|i| match i.get("text") {
                Some(Value::String(s)) => s.len() as u64,
                _ => content_len(i),
            })
            .sum(),
        v => value_len(v),
    }
}

fn size(value: &Value) -> Option<u64> {
    (!value.is_null()).then(|| value_len(value))
}

/// Only short identifier-like labels are kept.
fn label(label: &str) -> Option<&str> {
    let label = label.trim();
    (!label.is_empty()
        && label.len() <= 96
        && label
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.:/@".contains(&c)))
    .then_some(label)
}

fn parse_ts(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return if n < 100_000_000_000 {
            n.checked_mul(1000)
        } else {
            Some(n)
        };
    }
    let timestamp = value.as_str()?;
    DateTime::parse_from_rfc3339(timestamp)
        .or_else(|_| DateTime::parse_from_str(timestamp, "%Y-%m-%dT%H:%M:%S%.f%z"))
        .ok()
        .map(|dt| dt.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const SECRET: &str = "TOP-SECRET-PROMPT-CONTENT";

    fn session(dir: &Path, agent: &str, rel: &str, lines: &[Value]) -> Transcript {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&path, body).unwrap();
        Transcript {
            id: "sample-session".into(),
            agent: agent.into(),
            path,
            root: dir.into(),
            modified: 0,
            legacy_subagents: Vec::new(),
        }
    }
    fn at(s: i64) -> String {
        format!("2026-01-01T00:00:{s:02}.000Z")
    }
    fn base() -> i64 {
        parse_ts(&json!(at(0))).unwrap()
    }

    fn assert_private_report(session: &Transcript) {
        let report = usage(0, u64::MAX, std::slice::from_ref(session));
        let value = serde_json::to_value(&report).unwrap();
        let json = value.to_string();
        assert!(!json.contains(SECRET));
        assert!(!json.contains(session.path.to_str().unwrap()));
        assert!(!json.contains(&session.id));
        let keys =
            |v: &Value| -> HashSet<String> { v.as_object().unwrap().keys().cloned().collect() };
        assert_eq!(
            keys(&value),
            [
                "since",
                "sessions",
                "failedSessions",
                "partialSessions",
                "sessionsWithMcp",
                "calls",
                "tools"
            ]
            .map(String::from)
            .into()
        );
        for tool in value["tools"].as_array().unwrap() {
            // Allowlist guards against reintroducing IDs, paths, timestamps,
            // individual events or raw content into the IPC response.
            assert_eq!(
                keys(tool),
                [
                    "agent",
                    "server",
                    "tool",
                    "calls",
                    "errors",
                    "unpaired",
                    "subagentCalls",
                    "sessions",
                    "timedCalls",
                    "avgDuration",
                    "p95Duration",
                    "maxDuration",
                    "avgInputLen",
                    "avgOutputLen",
                ]
                .map(String::from)
                .into()
            );
        }
    }

    #[test]
    fn splits_mcp_names() {
        assert_eq!(
            split_name("mcp__github__create_pull_request"),
            Some(("github".into(), "create_pull_request".into()))
        );
        assert_eq!(
            split_name("mcp__plugin_docs__search__v2"),
            Some(("plugin_docs".into(), "search__v2".into()))
        );
        assert_eq!(
            split_name("mcp:docs:search"),
            Some(("docs".into(), "search".into()))
        );
        assert_eq!(split_name("Bash"), None);
        assert_eq!(split_name("mcp__github"), None);
        assert_eq!(split_name("mcp__a b__c"), None);
    }

    #[test]
    fn claude_pairs_mcp_calls_and_merges_subagent_files() {
        let dir = tempfile::tempdir().unwrap();
        let use_ = |id: &str, name: &str, s: i64, side: bool| {
            json!({"type":"assistant","timestamp":at(s),"isSidechain":side,
              "message":{"content":[{"type":"tool_use","id":id,"name":name,"input":{"q":SECRET}}]}})
        };
        let result = |id: &str, s: i64, err: bool| {
            json!({"type":"user","timestamp":at(s),
              "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":SECRET,"is_error":err}]}})
        };
        let s = session(
            dir.path(),
            "claude",
            "projects/p/s1.jsonl",
            &[
                use_("a", "mcp__github__search", 1, false),
                use_("b", "Bash", 2, false),
                result("a", 4, false),
                result("b", 5, false),
                use_("c", "mcp__github__search", 6, true),
                result("c", 7, true),
                use_("d", "mcp__docs__fetch", 8, false),
            ],
        );
        fs::create_dir_all(dir.path().join("projects/p/s1/subagents")).unwrap();
        fs::write(
            dir.path().join("projects/p/s1/subagents/agent-x.jsonl"),
            format!(
                "{}\n{}\n",
                use_("e", "mcp__docs__fetch", 10, false),
                result("e", 13, false)
            ),
        )
        .unwrap();
        let calls = parse(&s, 0..i64::MAX).unwrap().calls;
        let get = |id: &str| calls.iter().find(|c| c.call_id == id).unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(
            (
                get("a").server.as_str(),
                get("a").tool.as_str(),
                get("a").duration
            ),
            ("github", "search", Some(3000))
        );
        assert_eq!(get("a").start, base() + 1000);
        assert_eq!((get("c").lane, get("c").status), ("subagent", "error"));
        assert_eq!(get("d").status, "unpaired");
        assert_eq!((get("e").lane, get("e").duration), ("subagent", Some(3000)));
        assert!(get("a").input_len > 0 && get("a").output_len == Some(SECRET.len() as u64));
        assert_private_report(&s);
    }

    #[test]
    fn codex_end_event_is_authoritative() {
        let dir = tempfile::tempdir().unwrap();
        let s = session(
            dir.path(),
            "codex",
            "sessions/2026/01/01/rollout-1.jsonl",
            &[
                json!({"timestamp":at(0),"type":"session_meta","payload":{"source":{"subagent":{}}}}),
                json!({"timestamp":at(1),"type":"response_item","payload":{"type":"function_call",
                  "call_id":"c1","name":"mcp__node_repl__js","arguments":SECRET}}),
                json!({"timestamp":at(4),"type":"event_msg","payload":{"type":"mcp_tool_call_end","call_id":"c1",
                  "invocation":{"server":"node_repl","tool":"js","arguments":{"code":SECRET}},
                  "duration":{"secs":2,"nanos":500_000_000},"result":{"Ok":{"isError":true,"content":[]}}}}),
                json!({"timestamp":at(5),"type":"response_item","payload":{"type":"function_call_output",
                  "call_id":"c1","output":SECRET}}),
                json!({"timestamp":at(6),"type":"event_msg","payload":{"type":"mcp_tool_call_end","call_id":"c2",
                  "invocation":{"server":"docs","tool":"search"},"duration":{"secs":1,"nanos":0},"result":{"Ok":{}}}}),
                json!({"timestamp":at(7),"type":"response_item","payload":{"type":"function_call",
                  "call_id":"c3","name":"shell","arguments":"{}"}}),
            ],
        );
        let calls = parse(&s, 0..i64::MAX).unwrap().calls;
        assert_eq!(calls.len(), 2);
        let c1 = &calls[0];
        assert_eq!(
            (c1.status, c1.duration, c1.lane),
            ("error", Some(2500), "subagent")
        );
        assert_eq!(c1.start, base() + 1000);
        let c2 = &calls[1];
        assert_eq!((c2.server.as_str(), c2.tool.as_str()), ("docs", "search"));
        assert_eq!((c2.start, c2.status), (base() + 5000, "ok"));
        assert_private_report(&s);
    }

    #[test]
    fn codex_completed_mcp_items_are_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let item = |id: &str, server: &str, error: bool, secs: i64| {
            json!({"type":"McpToolCall","id":id,"server":server,"tool":"query_db",
              "arguments":{"sql":SECRET},"status":"completed",
              "result":{"content":[{"type":"text","text":SECRET}],"isError":error},
              "duration":{"secs":secs,"nanos":250_000_000}})
        };
        let s = session(
            dir.path(),
            "codex",
            "sessions/2026/11/29/rollout-1.jsonl",
            &[
                json!({"timestamp":at(0),"type":"session_meta","payload":{"source":"vscode"}}),
                json!({"timestamp":at(1),"type":"response_item","payload":{"type":"custom_tool_call",
                  "call_id":"x1","name":"exec","input":SECRET}}),
                json!({"timestamp":at(3),"type":"event_msg","payload":{"type":"item_completed",
                  "turn_id":"t1","item":item("exec-1","mini-sql-mcp",false,1),
                  "started_at_ms":base() + 1500,"completed_at_ms":base() + 2750}}),
                json!({"timestamp":at(5),"type":"event_msg","payload":{"type":"item_completed",
                  "turn_id":"t1","item":item("exec-2","codex_app",true,0)}}),
                json!({"timestamp":at(6),"type":"event_msg","payload":{"type":"item_completed",
                  "turn_id":"t1","item":{"type":"CommandExecution","id":"cmd-1"}}}),
            ],
        );
        let calls = parse(&s, 0..i64::MAX).unwrap().calls;
        assert_eq!(calls.len(), 2);
        let (a, b) = (&calls[0], &calls[1]);
        assert_eq!(
            (a.server.as_str(), a.tool.as_str()),
            ("mini-sql-mcp", "query_db")
        );
        assert_eq!(
            (a.start, a.duration, a.status),
            (base() + 1500, Some(1250), "ok")
        );
        assert_eq!(a.lane, "main");
        assert_eq!(
            (b.start, b.duration, b.status),
            (base() + 4750, Some(250), "error")
        );
        assert_private_report(&s);
    }

    #[test]
    fn codex_pairs_start_only_events_and_deduplicates_completion_formats() {
        let dir = tempfile::tempdir().unwrap();
        let s = session(
            dir.path(),
            "codex",
            "sessions/rollout-1.jsonl",
            &[
                json!({"timestamp":at(1),"type":"event_msg","payload":{"type":"mcp_tool_call_begin",
                    "call_id":"pending","invocation":{"server":"docs","tool":"search"}}}),
                json!({"timestamp":at(2),"type":"event_msg","payload":{"type":"item_started",
                    "item":{"type":"McpToolCall","id":"paired","server":"docs","tool":"search"}}}),
                json!({"timestamp":at(3),"type":"response_item","payload":{"type":"function_call",
                    "call_id":"paired","name":"mcp__docs__search"}}),
                json!({"timestamp":at(4),"type":"response_item","payload":{"type":"function_call_output",
                    "call_id":"paired","output":"{\"isError\":true}"}}),
                json!({"timestamp":at(5),"type":"event_msg","payload":{"type":"item_completed",
                    "item":{"type":"McpToolCall","id":"paired","server":"docs","tool":"search",
                        "status":"failed","result":{"isError":true}}}}),
                json!({"timestamp":at(6),"type":"event_msg","payload":{"type":"item_completed",
                    "item":{"type":"McpToolCall","id":"no-timing","server":"docs","tool":"search",
                        "status":"completed","result":""}}}),
                json!({"timestamp":at(7),"type":"response_item","payload":{"type":"function_call",
                    "call_id":"encoded","name":"mcp__docs__search"}}),
                json!({"timestamp":at(8),"type":"response_item","payload":{"type":"function_call_output",
                    "call_id":"encoded","output":"{\"isError\":true}"}}),
            ],
        );
        let report = usage(0, u64::MAX, &[s]);
        let [tool] = report.tools.as_slice() else {
            panic!("expected a single tool");
        };
        assert_eq!((tool.calls, tool.errors, tool.unpaired), (4, 2, 1));
        assert_eq!(
            (tool.timed_calls, tool.avg_duration, tool.p95_duration),
            (2, 2000, 3000)
        );
        assert!(tool.avg_output_len.is_some());
    }

    #[test]
    fn full_index_includes_old_list_entries_and_skips_removed_roots() {
        let temp = tempfile::tempdir().unwrap();
        let root = |agent: &str| Root {
            id: agent.into(),
            path: temp.path().join(agent).to_str().unwrap().into(),
            agent: agent.into(),
            label: agent.into(),
            custom: false,
            source: "builtin".into(),
        };
        let codex = root("codex");
        let claude = root("claude");
        let roots = [codex, claude];
        for i in 0..301 {
            session(
                Path::new(&roots[0].path),
                "codex",
                &format!("sessions/rollout-{i}.jsonl"),
                &[
                    json!({"type":"session_meta","payload":{"id":format!("session-{i}"),"cwd":"/project"}}),
                ],
            );
        }
        session(
            Path::new(&roots[0].path),
            "codex",
            "archived_sessions/rollout-0.jsonl",
            &[
                json!({"type":"session_meta","payload":{"id":"session-0","cwd":"/project"}}),
                json!({"timestamp":at(1),"type":"response_item","payload":{"type":"function_call",
                    "call_id":"a","name":"mcp__docs__search"}}),
            ],
        );
        session(
            Path::new(&roots[1].path),
            "claude",
            "projects/p/session-0.jsonl",
            &[
                json!({"type":"assistant","timestamp":at(1),"sessionId":"session-0","cwd":"/project",
                "message":{"content":[{"type":"tool_use","id":"b","name":"mcp__docs__search"}]}}),
            ],
        );
        session(
            Path::new(&roots[1].path),
            "claude",
            "projects/p/agent-child.jsonl",
            &[
                json!({"type":"assistant","timestamp":at(1),"sessionId":"session-0","cwd":"/project",
                "message":{"content":[{"type":"tool_use","id":"c","name":"mcp__docs__search"}]}}),
            ],
        );
        let mut scan = crate::collector::scan(
            &roots,
            &HashMap::new(),
            &HashSet::new(),
            &mut HashMap::new(),
            &Default::default(),
        );
        // Simulate a live copy disappearing after the scanner indexed it.
        let live = Path::new(&roots[0].path).join("sessions/rollout-0.jsonl");
        let indexed = scan
            .files
            .iter_mut()
            .find(|file| Path::new(&file.path) == live)
            .unwrap();
        indexed.modified = u64::MAX;
        fs::remove_file(live).unwrap();
        let report = usage(0, u64::MAX, &transcripts(scan.files.iter(), &roots));
        assert_eq!(
            (report.sessions, report.sessions_with_mcp, report.calls),
            (302, 2, 3)
        );
        assert_eq!(report.failed_sessions, 0);
        assert_eq!(report.tools[0].subagent_calls, 1);
        let report = usage(0, u64::MAX, &transcripts(scan.files.iter(), &roots[..1]));
        assert_eq!((report.sessions, report.calls), (301, 1));
    }

    #[test]
    fn filters_by_call_start_and_reports_incomplete_transcripts() {
        let dir = tempfile::tempdir().unwrap();
        let s = session(
            dir.path(),
            "claude",
            "projects/p/s1.jsonl",
            &[
                json!({"type":"assistant","timestamp":at(0),"message":{"content":[
                    {"type":"tool_use","id":"old-call","name":"mcp__docs__search"}]}}),
                json!({"type":"user","timestamp":at(2),"message":{"content":[
                    {"type":"tool_result","tool_use_id":"old-call","content":"old response"}]}}),
                json!({"type":"assistant","timestamp":at(1),"message":{"content":[
                    {"type":"tool_use","id":"in-range","name":"mcp__docs__search"}]}}),
                json!({"type":"user","timestamp":at(3),"message":{"content":[
                    {"type":"tool_result","tool_use_id":"in-range","content":"ok"}]}}),
                json!({"type":"assistant","timestamp":at(5),"message":{"content":[
                    {"type":"tool_use","id":"future-call","name":"mcp__docs__search"}]}}),
            ],
        );
        let mut file = OpenOptions::new().append(true).open(&s.path).unwrap();
        use std::io::Write;
        writeln!(file, "{{invalid tool record}}").unwrap();
        write!(file, "{{\"type\":\"tool").unwrap();
        let mut missing = session(dir.path(), "codex", "sessions/rollout-missing.jsonl", &[]);
        missing.id = "missing-session".into();
        fs::remove_file(&missing.path).unwrap();
        let since = (base() / 1000) as u64 + 1;
        let report = usage(since, since + 2, &[s, missing]);
        assert_eq!(
            (
                report.sessions,
                report.failed_sessions,
                report.partial_sessions
            ),
            (1, 1, 1)
        );
        assert_eq!((report.calls, report.tools[0].avg_output_len), (1, Some(2)));
        assert_eq!(
            parse_ts(&json!("2026-01-01T08:00:00.123456+08:00")),
            Some(base() + 123)
        );
        assert_eq!(parse_ts(&json!("2026-02-30T00:00:00Z")), None);
        assert_eq!(parse_ts(&json!(i64::MIN)), None);
        assert_eq!(duration_ms(&json!({"secs":u64::MAX})), None);
    }

    #[test]
    fn reports_per_agent_server_and_tool() {
        let call =
            |session: &str, agent: &str, tool: &str, duration: i64, status: &'static str| McpCall {
                agent: agent.into(),
                call_id: format!("{session}-{duration}"),
                server: "github".into(),
                tool: tool.into(),
                lane: if duration == 400 { "subagent" } else { "main" },
                start: duration,
                duration: (status != "unpaired").then_some(duration),
                status,
                input_len: 10,
                output_len: (status != "unpaired").then_some(20),
            };
        let calls = vec![
            call("s1", "claude", "search", 100, "ok"),
            call("s1", "claude", "search", 300, "error"),
            call("s2", "claude", "search", 400, "ok"),
            call("s2", "claude", "search", 0, "unpaired"),
            call("s3", "codex", "search", 50, "ok"),
            call("s3", "claude", "create_pr", 900, "ok"),
        ];
        let mut aggregate = Aggregate::default();
        aggregate.add_session(calls[0..2].iter().cloned());
        aggregate.add_session(calls[2..4].iter().cloned());
        aggregate.add_session(calls[4..6].iter().cloned());
        aggregate.add_session(std::iter::empty());
        aggregate.add_session(std::iter::empty());
        let r = aggregate.finish(7);
        assert_eq!(
            (r.since, r.sessions, r.sessions_with_mcp, r.calls),
            (7, 5, 3, 6)
        );
        assert_eq!(r.tools.len(), 3);
        let top = &r.tools[0];
        assert_eq!(
            (top.agent.as_str(), top.tool.as_str(), top.calls),
            ("claude", "search", 4)
        );
        assert_eq!(
            (top.errors, top.unpaired, top.subagent_calls, top.sessions),
            (1, 1, 1, 2)
        );
        assert_eq!(
            (top.avg_duration, top.p95_duration, top.max_duration),
            (266, 400, 400)
        );
        assert_eq!((top.avg_input_len, top.avg_output_len), (10, Some(20)));
        assert_eq!(percentile(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 95), 10);
        assert_eq!(percentile(&[5], 95), 5);
    }
}
