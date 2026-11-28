//! Session execution trajectories.
//!
//! Sessions are reduced to structure and timing only: event kind, call ids,
//! parent links, timestamps and agent labels. Tool inputs and outputs are read
//! transiently to compute a length and a normalized hash for loop detection;
//! their content is never returned or persisted.
use crate::model::Session;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
};

const MAX_LINE: u64 = 16 * 1024 * 1024;
const MAX_NODES: usize = 20_000;
const MAX_SUBAGENT_FILES: usize = 200;
pub const LOOP_THRESHOLD: usize = 3;
pub const ROOT: &str = "session";

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryNode {
    pub id: String,
    pub parent_id: Option<String>,
    pub seq: u32,
    /// `session` | `turn` | `agent` | `tool` | `mcp`
    pub kind: String,
    pub name: String,
    pub agent_label: String,
    pub call_id: Option<String>,
    /// Unix milliseconds.
    pub start: i64,
    pub end: Option<i64>,
    pub duration: i64,
    pub input_len: u64,
    pub input_hash: String,
    pub output_len: u64,
    /// `ok` | `error` | `aborted` | `unpaired` | `pending`
    pub status: String,
    pub looping: bool,
}
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryEdge {
    pub from: String,
    pub to: String,
    /// `call` | `spawn` | `next`
    pub kind: String,
    /// Milliseconds: parent start → child start for `call`/`spawn`,
    /// previous end → next start for `next`.
    pub gap: i64,
}
#[derive(Clone, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrajectoryLoop {
    pub name: String,
    pub hash: String,
    pub agent_label: String,
    pub count: usize,
    pub ids: Vec<String>,
}
#[derive(Clone, Default, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TrajectorySummary {
    pub session_id: String,
    pub agent: String,
    pub project: String,
    pub path: String,
    pub size: u64,
    pub modified: u64,
    pub parsed: bool,
    pub parent_session_id: Option<String>,
    pub start: i64,
    pub end: i64,
    pub duration: i64,
    pub nodes: usize,
    pub tools: usize,
    pub subagents: usize,
    pub errors: usize,
    pub loops: usize,
    pub slowest_id: Option<String>,
    pub slowest_name: String,
    pub slowest_duration: i64,
    pub truncated: bool,
}
#[derive(Clone, Default, Serialize, Deserialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Trajectory {
    pub summary: TrajectorySummary,
    pub nodes: Vec<TrajectoryNode>,
    pub edges: Vec<TrajectoryEdge>,
    pub loops: Vec<TrajectoryLoop>,
}

/// Only conversation transcripts are traceable. Index and history files such as
/// `~/.codex/session_index.jsonl` also carry session ids and must not shadow them;
/// Claude subagent files are merged into their parent session instead.
pub fn traceable(session: &Session) -> bool {
    let path = Path::new(&session.path);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let within = |dir: &str| path.components().any(|c| c.as_os_str() == dir);
    match session.agent.as_str() {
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

pub fn summary_for(session: &Session) -> TrajectorySummary {
    TrajectorySummary {
        session_id: session.id.clone(),
        agent: session.agent.clone(),
        project: session.project.clone(),
        path: session.path.clone(),
        size: session.size,
        modified: session.modified,
        ..Default::default()
    }
}

pub fn parse(session: &Session) -> Result<Trajectory, String> {
    let path = Path::new(&session.path);
    let mut builder = Builder::default();
    builder.push(node(ROOT, None, "session", "Session", "main", 0));
    match session.agent.as_str() {
        "claude" => {
            let mut state = Claude::default();
            builder.truncated |= each_line(path, |v| state.line(&mut builder, &v, None))?;
            for (file, lane) in claude_subagent_files(path, &session.id) {
                builder.truncated |=
                    each_line(&file, |v| state.line(&mut builder, &v, Some(&lane))).unwrap_or(true);
            }
            state.resolve(&mut builder);
        }
        "codex" => {
            let mut state = Codex::default();
            builder.truncated |= each_line(path, |v| state.line(&mut builder, &v))?;
            builder.parent_session = state.parent;
        }
        _ => return Err("Trajectories are available for Claude Code and Codex sessions".into()),
    }
    Ok(builder.finish(summary_for(session)))
}

fn node(
    id: &str,
    parent: Option<&str>,
    kind: &str,
    name: &str,
    label: &str,
    start: i64,
) -> TrajectoryNode {
    TrajectoryNode {
        id: id.into(),
        parent_id: parent.map(Into::into),
        seq: 0,
        kind: kind.into(),
        name: name.into(),
        agent_label: label.into(),
        call_id: None,
        start,
        end: None,
        duration: 0,
        input_len: 0,
        input_hash: String::new(),
        output_len: 0,
        status: "ok".into(),
        looping: false,
    }
}

#[derive(Default)]
struct Builder {
    nodes: Vec<TrajectoryNode>,
    index: HashMap<String, usize>,
    truncated: bool,
    parent_session: Option<String>,
}
impl Builder {
    fn push(&mut self, mut n: TrajectoryNode) -> Option<usize> {
        if let Some(&i) = self.index.get(&n.id) {
            return Some(i);
        }
        if self.nodes.len() >= MAX_NODES {
            self.truncated = true;
            return None;
        }
        n.seq = self.nodes.len() as u32;
        self.index.insert(n.id.clone(), self.nodes.len());
        self.nodes.push(n);
        Some(self.nodes.len() - 1)
    }
    fn get(&mut self, id: &str) -> Option<&mut TrajectoryNode> {
        self.index.get(id).map(|&i| &mut self.nodes[i])
    }
    fn touch(&mut self, id: &str, ts: i64) {
        if let Some(n) = self.get(id) {
            n.end = Some(n.end.map_or(ts, |e| e.max(ts)));
        }
    }
    fn complete(&mut self, call: &str, ts: i64, output: u64, error: bool) {
        if let Some(n) = self.get(call) {
            if n.end.is_none() || n.status == "pending" {
                n.end = Some(ts.max(n.start));
                n.output_len = output;
                n.status = if error { "error" } else { "ok" }.into();
            }
        }
    }
    fn finish(mut self, mut summary: TrajectorySummary) -> Trajectory {
        let nodes = &mut self.nodes;
        let first = nodes
            .iter()
            .skip(1)
            .map(|n| n.start)
            .filter(|&s| s > 0)
            .min();
        nodes[0].start = first.unwrap_or(0);
        // Unpaired calls end at the next observed event (adjacent timestamp difference).
        let mut next_start: Option<i64> = None;
        for i in (1..nodes.len()).rev() {
            let n = &mut nodes[i];
            if matches!(n.kind.as_str(), "tool" | "mcp" | "agent") && n.end.is_none() {
                match next_start.filter(|&s| s >= n.start) {
                    Some(s) => {
                        n.end = Some(s);
                        n.status = "unpaired".into();
                    }
                    None => n.status = "pending".into(),
                }
            }
            if n.start > 0 {
                next_start = Some(next_start.map_or(n.start, |s| s.max(n.start)));
            }
        }
        let index = &self.index;
        for _ in 0..2 {
            for i in (1..nodes.len()).rev() {
                let end = nodes[i].end.unwrap_or(nodes[i].start);
                if let Some(&p) = nodes[i].parent_id.as_ref().and_then(|p| index.get(p)) {
                    if nodes[p].kind != "tool" && nodes[p].kind != "mcp" || nodes[p].end.is_none() {
                        nodes[p].end = Some(nodes[p].end.map_or(end, |e| e.max(end)));
                    }
                }
            }
        }
        for n in nodes.iter_mut() {
            n.duration = n.end.map_or(0, |e| (e - n.start).max(0));
        }
        let mut groups: HashMap<(String, String, String), Vec<usize>> = HashMap::new();
        for (i, n) in nodes.iter().enumerate() {
            if matches!(n.kind.as_str(), "tool" | "mcp") && !n.input_hash.is_empty() {
                groups
                    .entry((n.agent_label.clone(), n.name.clone(), n.input_hash.clone()))
                    .or_default()
                    .push(i);
            }
        }
        let mut loops: Vec<_> = groups
            .into_iter()
            .filter(|(_, ids)| ids.len() >= LOOP_THRESHOLD)
            .map(|((agent_label, name, hash), ids)| {
                for &i in &ids {
                    nodes[i].looping = true;
                }
                TrajectoryLoop {
                    name,
                    hash,
                    agent_label,
                    count: ids.len(),
                    ids: ids.iter().map(|&i| nodes[i].id.clone()).collect(),
                }
            })
            .collect();
        loops.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.ids[0].cmp(&b.ids[0])));
        let mut edges = vec![];
        let mut last_child: HashMap<&str, usize> = HashMap::new();
        for (i, n) in nodes.iter().enumerate() {
            let Some(parent) = n.parent_id.as_deref() else {
                continue;
            };
            let Some(&p) = index.get(parent) else {
                continue;
            };
            edges.push(TrajectoryEdge {
                from: parent.into(),
                to: n.id.clone(),
                kind: if n.kind == "agent" { "spawn" } else { "call" }.into(),
                gap: n.start - nodes[p].start,
            });
            if let Some(prev) = last_child.insert(parent, i) {
                let prev = &nodes[prev];
                edges.push(TrajectoryEdge {
                    from: prev.id.clone(),
                    to: n.id.clone(),
                    kind: "next".into(),
                    gap: n.start - prev.end.unwrap_or(prev.start),
                });
            }
        }
        let calls = || {
            nodes
                .iter()
                .filter(|n| matches!(n.kind.as_str(), "tool" | "mcp" | "agent"))
        };
        let slowest = calls()
            .filter(|n| n.duration > 0)
            .max_by(|a, b| a.duration.cmp(&b.duration).then_with(|| b.seq.cmp(&a.seq)));
        summary.parsed = true;
        summary.parent_session_id = self.parent_session;
        summary.start = nodes[0].start;
        summary.end = nodes[0].end.unwrap_or(nodes[0].start);
        summary.duration = nodes[0].duration;
        summary.nodes = nodes.len();
        summary.tools = calls().filter(|n| n.kind != "agent").count();
        summary.subagents = calls().filter(|n| n.kind == "agent").count();
        summary.errors = calls().filter(|n| n.status == "error").count();
        summary.loops = loops.len();
        summary.slowest_id = slowest.map(|n| n.id.clone());
        summary.slowest_name = slowest.map(|n| n.name.clone()).unwrap_or_default();
        summary.slowest_duration = slowest.map_or(0, |n| n.duration);
        summary.truncated = self.truncated;
        Trajectory {
            summary,
            nodes: self.nodes,
            edges,
            loops,
        }
    }
}

/// Streams JSON lines with a per-line memory bound. Returns whether any line was skipped.
fn each_line(path: &Path, mut f: impl FnMut(Value)) -> Result<bool, String> {
    let mut reader = BufReader::new(fs::File::open(path).map_err(|e| e.to_string())?);
    let mut buf = Vec::new();
    let mut skipped = false;
    loop {
        buf.clear();
        let read = (&mut reader)
            .take(MAX_LINE)
            .read_until(b'\n', &mut buf)
            .map_err(|e| e.to_string())?;
        if read == 0 {
            break;
        }
        if buf.last() != Some(&b'\n') && read as u64 == MAX_LINE {
            skipped = true;
            reader.skip_until(b'\n').map_err(|e| e.to_string())?;
            continue;
        }
        if let Ok(value) = serde_json::from_slice::<Value>(&buf) {
            f(value);
        }
    }
    Ok(skipped)
}

pub fn parse_ts(value: &Value) -> Option<i64> {
    if let Some(n) = value.as_i64() {
        return Some(if n < 100_000_000_000 { n * 1000 } else { n });
    }
    let s = value.as_str()?;
    let b = s.as_bytes();
    let n = |r: std::ops::Range<usize>| s.get(r).and_then(|x| x.parse::<i64>().ok());
    if b.len() < 19
        || b[4] != b'-'
        || b[7] != b'-'
        || !matches!(b[10], b'T' | b't' | b' ')
        || b[13] != b':'
        || b[16] != b':'
    {
        return None;
    }
    let (y, mo, d, h, mi, se) = (
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    );
    let mut i = 19;
    let mut ms = 0;
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        i = start;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let frac = &s[start..i];
        ms = format!("{:0<3}", &frac[..frac.len().min(3)]).parse().ok()?;
    }
    let offset = match b.get(i) {
        None | Some(b'Z' | b'z') => 0,
        Some(&sign @ (b'+' | b'-')) => {
            let rest = s[i + 1..].replace(':', "");
            let hours = rest.get(0..2)?.parse::<i64>().ok()?;
            let minutes = rest
                .get(2..4)
                .and_then(|m| m.parse::<i64>().ok())
                .unwrap_or(0);
            (if sign == b'+' { 1 } else { -1 }) * (hours * 3600 + minutes * 60)
        }
        _ => return None,
    };
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((mo + 9) % 12) + 2) / 5 + d - 1;
    let days = era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468;
    Some((days * 86400 + h * 3600 + mi * 60 + se - offset) * 1000 + ms)
}

/// FNV-1a over a whitespace-collapsed, case-folded canonical form so trivially
/// different invocations of the same call share a hash.
pub fn fingerprint(value: &Value) -> (u64, String) {
    let raw = match value {
        Value::Null => return (0, String::new()),
        Value::String(s) => s.clone(),
        v => v.to_string(),
    };
    let mut canonical = String::new();
    match value {
        Value::String(s) => match serde_json::from_str::<Value>(s) {
            Ok(v) if v.is_object() || v.is_array() => canonicalize(&v, &mut canonical),
            _ => canonical.push_str(s),
        },
        v => canonicalize(v, &mut canonical),
    }
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut space = false;
    for c in canonical.trim().chars().flat_map(char::to_lowercase) {
        if c.is_whitespace() {
            space = true;
            continue;
        }
        if space {
            hash = (hash ^ b' ' as u64).wrapping_mul(0x100000001b3);
            space = false;
        }
        let mut utf8 = [0; 4];
        for byte in c.encode_utf8(&mut utf8).bytes() {
            hash = (hash ^ byte as u64).wrapping_mul(0x100000001b3);
        }
    }
    (raw.len() as u64, format!("{hash:016x}"))
}

/// Key-sorted serialization, independent of serde_json's map ordering feature.
fn canonicalize(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String(k.clone()).to_string());
                out.push(':');
                canonicalize(&map[k], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, v) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                canonicalize(v, out);
            }
            out.push(']');
        }
        v => out.push_str(&v.to_string()),
    }
}

fn content_len(value: &Value) -> u64 {
    match value {
        Value::Null => 0,
        Value::String(s) => s.len() as u64,
        Value::Array(items) => items
            .iter()
            .map(|i| match i.get("text") {
                Some(Value::String(s)) => s.len() as u64,
                _ => content_len(i),
            })
            .sum(),
        v => v.to_string().len() as u64,
    }
}

/// Only short identifier-like labels are kept; anything resembling free text is dropped.
fn label(value: &Value, fallback: &str) -> String {
    value
        .as_str()
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 96
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.:/@".contains(c))
        })
        .unwrap_or(fallback)
        .to_string()
}

fn tool_kind(name: &str) -> &'static str {
    if matches!(name, "Task" | "Agent") || name.ends_with("spawn_agent") {
        "agent"
    } else if name.starts_with("mcp__") || name.starts_with("mcp:") {
        "mcp"
    } else {
        "tool"
    }
}

#[derive(Default)]
struct Claude {
    turn: Option<String>,
    turns: usize,
    /// message uuid → lane key (`None` = main lane)
    lanes: HashMap<String, Option<String>>,
    /// subagent id → agent node reported by the Task result
    agents: HashMap<String, String>,
    /// lane key → first timestamp
    lane_start: HashMap<String, i64>,
    last_ts: i64,
}
impl Claude {
    fn line(&mut self, b: &mut Builder, v: &Value, forced: Option<&str>) {
        let kind = v["type"].as_str().unwrap_or("");
        if !matches!(kind, "user" | "assistant") {
            return;
        }
        let ts = parse_ts(&v["timestamp"]).unwrap_or(self.last_ts);
        self.last_ts = self.last_ts.max(ts);
        let uuid = v["uuid"].as_str().unwrap_or("").to_string();
        let lane = if forced.is_some() || v["isSidechain"].as_bool() == Some(true) {
            Some(
                v["agentId"]
                    .as_str()
                    .map(String::from)
                    .or_else(|| {
                        v["parentUuid"]
                            .as_str()
                            .and_then(|p| self.lanes.get(p).cloned().flatten())
                    })
                    .or_else(|| forced.map(String::from))
                    .unwrap_or_else(|| uuid.clone()),
            )
        } else {
            None
        };
        if !uuid.is_empty() {
            self.lanes.insert(uuid.clone(), lane.clone());
        }
        let parent = match &lane {
            Some(key) => {
                self.lane_start.entry(key.clone()).or_insert(ts);
                format!("lane:{key}")
            }
            None => self.turn.clone().unwrap_or_else(|| ROOT.into()),
        };
        let content = &v["message"]["content"];
        let items = content.as_array().map(Vec::as_slice).unwrap_or_default();
        if kind == "user" {
            let results: Vec<_> = items
                .iter()
                .filter(|i| i["type"] == "tool_result")
                .collect();
            for r in &results {
                let Some(id) = r["tool_use_id"].as_str() else {
                    continue;
                };
                b.complete(
                    id,
                    ts,
                    content_len(&r["content"]),
                    r["is_error"].as_bool() == Some(true),
                );
                if let Some(agent) = v["toolUseResult"]["agentId"].as_str() {
                    if b.get(id).is_some_and(|n| n.kind == "agent") {
                        self.agents.insert(agent.into(), id.into());
                    }
                }
            }
            if results.is_empty()
                && lane.is_none()
                && v["isMeta"].as_bool() != Some(true)
                && (content.is_string() || !items.is_empty())
            {
                self.turns += 1;
                let id = if uuid.is_empty() {
                    format!("turn-{}", self.turns)
                } else {
                    uuid.clone()
                };
                let mut n = node(
                    &id,
                    Some(ROOT),
                    "turn",
                    &format!("Turn {}", self.turns),
                    "main",
                    ts,
                );
                n.input_len = content_len(content);
                n.end = Some(ts);
                if b.push(n).is_some() {
                    self.turn = Some(id);
                }
            }
        } else {
            for item in items.iter().filter(|i| i["type"] == "tool_use") {
                let Some(id) = item["id"].as_str() else {
                    continue;
                };
                let name = label(&item["name"], "tool");
                let kind = tool_kind(&name);
                let agent_label = if kind == "agent" {
                    label(&item["input"]["subagent_type"], "subagent")
                } else if lane.is_some() {
                    "subagent".into()
                } else {
                    "main".into()
                };
                let mut n = node(id, Some(&parent), kind, &name, &agent_label, ts);
                n.call_id = Some(id.into());
                (n.input_len, n.input_hash) = fingerprint(&item["input"]);
                b.push(n);
            }
        }
        if lane.is_none() {
            if let Some(turn) = self.turn.clone() {
                b.touch(&turn, ts);
            }
        }
    }
    /// Attach sidechain lanes to their Task node: exact subagent id first, then
    /// the Task whose window contains the lane's first event.
    fn resolve(&mut self, b: &mut Builder) {
        let mut claimed: HashSet<String> = self
            .agents
            .iter()
            .filter(|(agent, _)| self.lane_start.contains_key(*agent))
            .map(|(_, node)| node.clone())
            .collect();
        let mut lanes: Vec<_> = self
            .lane_start
            .iter()
            .map(|(k, &t)| (k.clone(), t))
            .collect();
        lanes.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        for (key, start) in lanes {
            let target = self.agents.get(&key).cloned().or_else(|| {
                let found = b
                    .nodes
                    .iter()
                    .filter(|n| {
                        n.kind == "agent"
                            && !claimed.contains(&n.id)
                            && n.start <= start
                            && n.end.is_none_or(|e| e >= start)
                    })
                    .max_by_key(|n| (n.start, n.seq))
                    .map(|n| n.id.clone());
                if let Some(id) = &found {
                    claimed.insert(id.clone());
                }
                found
            });
            let placeholder = format!("lane:{key}");
            let (parent, agent_label) =
                match target.and_then(|t| b.get(&t).map(|n| (t, n.agent_label.clone()))) {
                    Some(found) => found,
                    None => (ROOT.to_string(), "subagent".to_string()),
                };
            for n in b
                .nodes
                .iter_mut()
                .filter(|n| n.parent_id.as_deref() == Some(&placeholder))
            {
                n.parent_id = Some(parent.clone());
                if n.kind != "agent" {
                    n.agent_label = agent_label.clone();
                }
            }
        }
    }
}

fn claude_subagent_files(path: &Path, session: &str) -> Vec<(std::path::PathBuf, String)> {
    let lane = |p: &Path| {
        p.file_stem()
            .unwrap_or_default()
            .to_string_lossy()
            .trim_start_matches("agent-")
            .to_string()
    };
    let mut files = vec![];
    if let (Some(dir), Some(stem)) = (path.parent(), path.file_stem()) {
        if let Ok(entries) = fs::read_dir(dir.join(stem).join("subagents")) {
            files.extend(
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "jsonl") && !p.is_symlink())
                    .take(MAX_SUBAGENT_FILES)
                    .map(|p| {
                        let l = lane(&p);
                        (p, l)
                    }),
            );
        }
        // Earlier releases wrote sidechains as sibling `agent-*.jsonl` files.
        if let Ok(entries) = fs::read_dir(dir) {
            for p in entries.flatten().map(|e| e.path()).take(4096) {
                if files.len() >= MAX_SUBAGENT_FILES {
                    break;
                }
                let name = p.file_name().unwrap_or_default().to_string_lossy();
                if !name.starts_with("agent-") || !name.ends_with(".jsonl") || p.is_symlink() {
                    continue;
                }
                let Ok(file) = fs::File::open(&p) else {
                    continue;
                };
                let mut first = Vec::new();
                if BufReader::new(file.take(64 * 1024))
                    .read_until(b'\n', &mut first)
                    .is_ok()
                    && serde_json::from_slice::<Value>(&first)
                        .is_ok_and(|v| v["sessionId"].as_str() == Some(session))
                {
                    let l = lane(&p);
                    files.push((p, l));
                }
            }
        }
    }
    files.sort();
    files
}

#[derive(Default)]
struct Codex {
    meta: bool,
    parent: Option<String>,
    turn: Option<String>,
    last_ts: i64,
}
impl Codex {
    fn line(&mut self, b: &mut Builder, v: &Value) {
        let ts = parse_ts(&v["timestamp"]).unwrap_or(self.last_ts);
        self.last_ts = self.last_ts.max(ts);
        let p = &v["payload"];
        let kind = p["type"].as_str().unwrap_or("");
        match v["type"].as_str().unwrap_or("") {
            "session_meta" if !self.meta => {
                self.meta = true;
                if p["source"].get("subagent").is_some() {
                    b.nodes[0].agent_label = "subagent".into();
                }
                self.parent = p["parent_thread_id"].as_str().map(String::from);
            }
            "event_msg" => match kind {
                "task_started" => {
                    let Some(id) = p["turn_id"].as_str() else {
                        return;
                    };
                    let count = b.nodes.iter().filter(|n| n.kind == "turn").count() + 1;
                    let label = b.nodes[0].agent_label.clone();
                    let mut n = node(id, Some(ROOT), "turn", &format!("Turn {count}"), &label, ts);
                    n.end = Some(ts);
                    if b.push(n).is_some() {
                        self.turn = Some(id.into());
                    }
                }
                "task_complete" | "turn_aborted" => {
                    let id = p["turn_id"]
                        .as_str()
                        .map(String::from)
                        .or(self.turn.clone());
                    if let Some(n) = id.as_deref().and_then(|id| b.get(id)) {
                        n.end = Some(ts.max(n.start));
                        if kind == "turn_aborted" {
                            n.status = "aborted".into();
                        }
                    }
                }
                "user_message" => {
                    let len = content_len(&p["message"]);
                    if let Some(n) = self.turn.clone().as_deref().and_then(|id| b.get(id)) {
                        if n.input_len == 0 {
                            n.input_len = len;
                        }
                    }
                }
                "mcp_tool_call_end" => {
                    let Some(call) = p["call_id"].as_str() else {
                        return;
                    };
                    let inv = &p["invocation"];
                    let name = match (inv["server"].as_str(), inv["tool"].as_str()) {
                        (Some(_), Some(_)) => format!(
                            "{}.{}",
                            label(&inv["server"], "mcp"),
                            label(&inv["tool"], "tool")
                        ),
                        _ => "mcp".into(),
                    };
                    let error = p["result"].get("Err").is_some()
                        || p["result"]["Ok"]["isError"].as_bool() == Some(true);
                    let elapsed = p["duration"]["secs"].as_i64().unwrap_or(0) * 1000
                        + p["duration"]["nanos"].as_i64().unwrap_or(0) / 1_000_000;
                    if b.get(call).is_none() {
                        let parent = self.parent_of(b, p);
                        let label = b.nodes[0].agent_label.clone();
                        let mut n = node(call, Some(&parent), "mcp", &name, &label, ts - elapsed);
                        n.call_id = Some(call.into());
                        (n.input_len, n.input_hash) = fingerprint(&inv["arguments"]);
                        b.push(n);
                    }
                    // The MCP end event is authoritative over the later output record.
                    b.complete(call, ts, content_len(&p["result"]), error);
                    if let Some(n) = b.get(call) {
                        n.kind = "mcp".into();
                        n.name = name;
                        if error {
                            n.status = "error".into();
                        }
                    }
                }
                "exec_command_end" | "patch_apply_end" => {
                    let failed = p["success"].as_bool() == Some(false)
                        || p["exit_code"].as_i64().is_some_and(|c| c != 0);
                    if let Some(n) = p["call_id"].as_str().and_then(|c| b.get(c)) {
                        if failed {
                            n.status = "error".into();
                        }
                    }
                }
                _ => {}
            },
            "response_item" => match kind {
                "function_call" | "custom_tool_call" | "local_shell_call" | "web_search_call"
                | "tool_search_call" => {
                    let Some(call) = p["call_id"].as_str().or_else(|| p["id"].as_str()) else {
                        return;
                    };
                    let name = match kind {
                        "local_shell_call" => "shell".into(),
                        "web_search_call" => "web_search".into(),
                        "tool_search_call" => "tool_search".into(),
                        _ => label(&p["name"], "tool"),
                    };
                    let parent = self.parent_of(b, p);
                    let tool = tool_kind(&name);
                    let label = if tool == "agent" {
                        "subagent".into()
                    } else {
                        b.nodes[0].agent_label.clone()
                    };
                    let mut n = node(call, Some(&parent), tool, &name, &label, ts);
                    n.call_id = Some(call.into());
                    let input = [&p["arguments"], &p["input"], &p["action"]]
                        .into_iter()
                        .find(|x| !x.is_null())
                        .cloned()
                        .unwrap_or(Value::Null);
                    (n.input_len, n.input_hash) = fingerprint(&input);
                    if kind == "web_search_call" {
                        n.end = Some(ts);
                    }
                    b.push(n);
                }
                "function_call_output" | "custom_tool_call_output" | "local_shell_call_output" => {
                    if let Some(call) = p["call_id"].as_str() {
                        let error = p["output"]["success"].as_bool() == Some(false);
                        b.complete(call, ts, content_len(&p["output"]), error);
                    }
                }
                _ => {}
            },
            _ => {}
        }
        if let Some(turn) = self.turn.clone() {
            if b.get(&turn).is_some_and(|n| n.status != "aborted") {
                b.touch(&turn, ts);
            }
        }
    }
    /// Passthrough turn ids may use a different namespace than `task_started`;
    /// only trust them when they name a known turn.
    fn parent_of(&self, b: &Builder, p: &Value) -> String {
        p["internal_chat_message_metadata_passthrough"]["turn_id"]
            .as_str()
            .or(p["turn_id"].as_str())
            .filter(|id| b.index.contains_key(*id))
            .map(String::from)
            .or(self.turn.clone())
            .unwrap_or_else(|| ROOT.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn session(dir: &Path, agent: &str, name: &str, lines: &[Value]) -> Session {
        let path = dir.join(name);
        let mut f = fs::File::create(&path).unwrap();
        for l in lines {
            writeln!(f, "{l}").unwrap();
        }
        Session {
            id: "s1".into(),
            agent: agent.into(),
            project: "/p".into(),
            path: path.to_string_lossy().into(),
            size: 1,
            modified: 1,
            confidence: "metadata".into(),
        }
    }
    fn at(s: u32) -> String {
        format!("2026-11-28T10:00:{s:02}.000Z")
    }

    #[test]
    fn only_transcripts_are_traceable() {
        let s = |agent: &str, path: &str| Session {
            id: "x".into(),
            agent: agent.into(),
            project: String::new(),
            path: path.into(),
            size: 0,
            modified: 0,
            confidence: String::new(),
        };
        for (agent, path, expected) in [
            (
                "codex",
                "/h/.codex/sessions/2026/11/27/rollout-1-x.jsonl",
                true,
            ),
            (
                "codex",
                "/h/.codex/archived_sessions/rollout-2-x.jsonl",
                true,
            ),
            ("codex", "/h/.codex/session_index.jsonl", false),
            ("codex", "/h/.codex/history.jsonl", false),
            ("claude", "/h/.claude/projects/-p/abc.jsonl", true),
            ("claude", "/h/.claude/projects/-p/agent-1.jsonl", false),
            (
                "claude",
                "/h/.claude/projects/-p/abc/subagents/agent-1.jsonl",
                false,
            ),
            ("claude", "/h/.claude/history.jsonl", false),
            ("gemini", "/h/.gemini/projects/a.jsonl", false),
        ] {
            assert_eq!(traceable(&s(agent, path)), expected, "{path}");
        }
    }

    #[test]
    fn timestamps_parse_with_offsets_and_fractions() {
        assert_eq!(parse_ts(&json!("1970-01-01T00:00:01.5Z")), Some(1500));
        assert_eq!(parse_ts(&json!("1970-01-01T08:00:00+08:00")), Some(0));
        assert_eq!(
            parse_ts(&json!("2026-11-28T10:00:00.123456Z")),
            Some(1_795_860_000_123)
        );
        assert_eq!(parse_ts(&json!(1_795_860_000)), Some(1_795_860_000_000));
        assert_eq!(parse_ts(&json!("yesterday")), None);
    }

    #[test]
    fn similar_inputs_share_a_fingerprint() {
        let (len, a) = fingerprint(&json!({"command": "ls  -la", "path": "/x"}));
        let (_, b) = fingerprint(&json!("{\"path\":\"/x\",\"command\":\"LS -la\"}"));
        assert_eq!(a, b);
        assert!(len > 0);
        assert_ne!(a, fingerprint(&json!({"command": "ls"})).1);
    }

    #[test]
    fn claude_pairs_tools_attaches_sidechains_and_detects_loops() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "TOP-SECRET-PROMPT-AND-OUTPUT";
        let bash = |id: &str, s: u32| {
            json!({"type":"assistant","uuid":format!("a-{id}"),"parentUuid":"u1","timestamp":at(s),
              "message":{"content":[{"type":"tool_use","id":id,"name":"Bash","input":{"command":"cargo test"}}]}})
        };
        let result = |id: &str, s: u32, err: bool| {
            json!({"type":"user","uuid":format!("r-{id}"),"parentUuid":format!("a-{id}"),"timestamp":at(s),
              "message":{"content":[{"type":"tool_result","tool_use_id":id,"content":secret,"is_error":err}]}})
        };
        let s = session(
            dir.path(),
            "claude",
            "s1.jsonl",
            &[
                json!({"type":"user","uuid":"u1","parentUuid":null,"timestamp":at(0),"sessionId":"s1","message":{"content":secret}}),
                bash("t1", 1),
                result("t1", 3, false),
                bash("t2", 4),
                result("t2", 9, true),
                bash("t3", 10),
                result("t3", 11, false),
                json!({"type":"assistant","uuid":"a-task","parentUuid":"r-t3","timestamp":at(12),
                  "message":{"content":[{"type":"tool_use","id":"task1","name":"Task","input":{"subagent_type":"Explore","prompt":secret}}]}}),
                json!({"type":"user","uuid":"sc1","parentUuid":null,"isSidechain":true,"timestamp":at(13),"message":{"content":secret}}),
                json!({"type":"assistant","uuid":"sc2","parentUuid":"sc1","isSidechain":true,"timestamp":at(14),
                  "message":{"content":[{"type":"tool_use","id":"g1","name":"mcp__docs__search","input":{"q":secret}}]}}),
                json!({"type":"user","uuid":"sc3","parentUuid":"sc2","isSidechain":true,"timestamp":at(16),
                  "message":{"content":[{"type":"tool_result","tool_use_id":"g1","content":secret}]}}),
                json!({"type":"user","uuid":"r-task","parentUuid":"a-task","timestamp":at(20),"toolUseResult":{"agentId":"ag1"},
                  "message":{"content":[{"type":"tool_result","tool_use_id":"task1","content":[{"type":"text","text":secret}]}]}}),
                json!({"type":"assistant","uuid":"a-last","parentUuid":"r-task","timestamp":at(21),
                  "message":{"content":[{"type":"tool_use","id":"t4","name":"Read","input":{"file_path":"/a"}}]}}),
            ],
        );
        let t = parse(&s).unwrap();
        let get = |id: &str| t.nodes.iter().find(|n| n.id == id).unwrap();
        assert_eq!(get("u1").kind, "turn");
        assert_eq!(get("t1").parent_id.as_deref(), Some("u1"));
        assert_eq!(get("t1").duration, 2000);
        assert_eq!(get("t2").status, "error");
        assert_eq!(get("t1").output_len, secret.len() as u64);
        let task = get("task1");
        assert_eq!(
            (task.kind.as_str(), task.agent_label.as_str()),
            ("agent", "Explore")
        );
        assert_eq!(task.duration, 8000);
        let mcp = get("g1");
        assert_eq!(mcp.kind, "mcp");
        assert_eq!(mcp.parent_id.as_deref(), Some("task1"));
        assert_eq!(mcp.agent_label, "Explore");
        assert_eq!(get("t4").status, "pending");
        assert_eq!(get("u1").end, Some(1_795_860_021_000));
        assert_eq!(t.loops.len(), 1);
        assert_eq!(t.loops[0].count, 3);
        assert!(get("t3").looping && !get("t4").looping);
        assert_eq!(t.summary.slowest_id.as_deref(), Some("task1"));
        assert_eq!(
            (t.summary.tools, t.summary.subagents, t.summary.errors),
            (5, 1, 1)
        );
        assert!(t
            .edges
            .iter()
            .any(|e| e.kind == "spawn" && e.to == "task1" && e.from == "u1"));
        let next = t
            .edges
            .iter()
            .find(|e| e.kind == "next" && e.to == "t2")
            .unwrap();
        assert_eq!((next.from.as_str(), next.gap), ("t1", 1000));
        let json = serde_json::to_string(&t).unwrap();
        assert!(!json.contains(secret) && !json.contains("cargo test"));
    }

    #[test]
    fn claude_subagent_transcripts_in_separate_files_are_linked() {
        let dir = tempfile::tempdir().unwrap();
        let s = session(
            dir.path(),
            "claude",
            "s1.jsonl",
            &[
                json!({"type":"user","uuid":"u1","timestamp":at(0),"message":{"content":"x"}}),
                json!({"type":"assistant","uuid":"a1","timestamp":at(1),
                  "message":{"content":[{"type":"tool_use","id":"task","name":"Task","input":{"subagent_type":"general-purpose"}}]}}),
                json!({"type":"user","uuid":"r1","timestamp":at(9),"toolUseResult":{"agentId":"abc"},
                  "message":{"content":[{"type":"tool_result","tool_use_id":"task","content":"done"}]}}),
            ],
        );
        let sub = dir.path().join("s1").join("subagents");
        fs::create_dir_all(&sub).unwrap();
        let mut f = fs::File::create(sub.join("agent-abc.jsonl")).unwrap();
        for l in [
            json!({"type":"assistant","uuid":"x1","isSidechain":true,"timestamp":at(2),
              "message":{"content":[{"type":"tool_use","id":"grep1","name":"Grep","input":{"pattern":"a"}}]}}),
            json!({"type":"user","uuid":"x2","parentUuid":"x1","isSidechain":true,"timestamp":at(4),
              "message":{"content":[{"type":"tool_result","tool_use_id":"grep1","content":"r"}]}}),
        ] {
            writeln!(f, "{l}").unwrap();
        }
        let t = parse(&s).unwrap();
        let grep = t.nodes.iter().find(|n| n.id == "grep1").unwrap();
        assert_eq!(grep.parent_id.as_deref(), Some("task"));
        assert_eq!(grep.agent_label, "general-purpose");
        assert_eq!(grep.duration, 2000);
    }

    #[test]
    fn codex_turns_function_calls_and_mcp_are_structured() {
        let dir = tempfile::tempdir().unwrap();
        let secret = "PRIVATE-ARGUMENTS";
        let meta = |id: &str| json!({"timestamp":at(0),"type":"session_meta","payload":{"id":id,"cwd":"/p","source":{"subagent":{"other":"x"}},"parent_thread_id":"parent-1"}});
        let call = |id: &str, s: u32| {
            json!({"timestamp":at(s),"type":"response_item","payload":{"type":"custom_tool_call","call_id":id,"name":"exec","input":secret,
              "internal_chat_message_metadata_passthrough":{"turn_id":"turn-1"}}})
        };
        let out = |id: &str, s: u32| json!({"timestamp":at(s),"type":"response_item","payload":{"type":"custom_tool_call_output","call_id":id,"output":[{"type":"text","text":secret}]}});
        let s = session(
            dir.path(),
            "codex",
            "rollout.jsonl",
            &[
                meta("s1"),
                meta("other"),
                json!({"timestamp":at(1),"type":"event_msg","payload":{"type":"task_started","turn_id":"turn-1"}}),
                json!({"timestamp":at(1),"type":"event_msg","payload":{"type":"user_message","message":secret}}),
                call("c1", 2),
                out("c1", 3),
                call("c2", 4),
                out("c2", 6),
                call("c1", 2),
                json!({"timestamp":at(7),"type":"response_item","payload":{"type":"function_call","call_id":"m1","name":"js","arguments":"{}"}}),
                json!({"timestamp":at(9),"type":"event_msg","payload":{"type":"mcp_tool_call_end","call_id":"m1",
                  "invocation":{"server":"node_repl","tool":"js","arguments":{"code":secret}},"duration":{"secs":2,"nanos":0},"result":{"Err":secret}}}),
                json!({"timestamp":at(10),"type":"response_item","payload":{"type":"function_call_output","call_id":"m1","output":secret}}),
                json!({"timestamp":at(11),"type":"event_msg","payload":{"type":"patch_apply_end","call_id":"c2","success":false}}),
                json!({"timestamp":at(12),"type":"event_msg","payload":{"type":"task_complete","turn_id":"turn-1"}}),
            ],
        );
        let t = parse(&s).unwrap();
        let get = |id: &str| t.nodes.iter().find(|n| n.id == id).unwrap();
        assert_eq!(t.summary.parent_session_id.as_deref(), Some("parent-1"));
        assert_eq!(t.nodes[0].agent_label, "subagent");
        assert_eq!(get("turn-1").input_len, secret.len() as u64);
        assert_eq!(get("turn-1").duration, 11_000);
        assert_eq!(t.nodes.iter().filter(|n| n.id == "c1").count(), 1);
        assert_eq!(get("c1").parent_id.as_deref(), Some("turn-1"));
        assert_eq!(get("c2").duration, 2000);
        assert_eq!(get("c2").status, "error");
        let m = get("m1");
        assert_eq!(
            (m.kind.as_str(), m.name.as_str(), m.status.as_str()),
            ("mcp", "node_repl.js", "error")
        );
        assert_eq!(m.duration, 2000);
        assert_eq!(t.summary.duration, 11_000);
        assert!(t.loops.is_empty());
        let json = serde_json::to_string(&t).unwrap();
        assert!(!json.contains(secret));
    }

    #[test]
    fn oversized_lines_are_skipped_and_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.jsonl");
        let mut f = fs::File::create(&path).unwrap();
        f.write_all(&vec![b'x'; MAX_LINE as usize + 10]).unwrap();
        writeln!(f).unwrap();
        writeln!(f, "{}", json!({"a": 1})).unwrap();
        let mut seen = 0;
        assert!(each_line(&path, |_| seen += 1).unwrap());
        assert_eq!(seen, 1);
    }
}
