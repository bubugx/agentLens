//! Token usage extraction from session files.
//!
//! Only numeric usage counters are deserialized; prompts, messages and tool
//! payloads are skipped by serde without being retained. Parsed state is keyed
//! by the file fingerprint and resumed from the last complete line.
use crate::{collector::fingerprint, model::*};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Claude Code: per-message `message.usage`, repeated for each streamed block.
    Claude,
    /// Codex: cumulative `total_token_usage` in `token_count` events.
    Codex,
}
impl Format {
    pub fn agent(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
        }
    }
}
pub fn supported(agent: &str) -> bool {
    matches!(agent, "claude" | "codex")
}
pub fn format(agent: &str, path: &Path) -> Option<Format> {
    if path.extension().is_none_or(|e| e != "jsonl") {
        return None;
    }
    // Project roots may contain copies of agent stores, e.g. `<repo>/.claude/projects`.
    path.components()
        .find_map(|c| match c.as_os_str().to_str() {
            Some(".claude") => Some(Format::Claude),
            Some(".codex") => Some(Format::Codex),
            _ => None,
        })
        .or(match agent {
            "claude" => Some(Format::Claude),
            "codex" => Some(Format::Codex),
            _ => None,
        })
}
/// Stable across moves (Codex archives rollouts by renaming them).
pub fn key(agent: &str, path: &Path) -> String {
    format!(
        "{agent}:{}",
        path.file_name().unwrap_or_default().to_string_lossy()
    )
}

#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct UsageState {
    pub identity: String,
    pub offset: u64,
    pub usage: TokenUsage,
    /// Hash of the last Claude message id and its counted usage, so a streamed
    /// message split across a resume boundary is not counted twice.
    pub last_key: u64,
    pub last: TokenUsage,
}
#[derive(Clone, Default, Debug, PartialEq, Eq)]
pub struct SessionUsage {
    pub key: String,
    pub path: String,
    pub agent: String,
    pub session_id: String,
    pub project: String,
    pub state: UsageState,
    pub updated: u64,
}

#[derive(Deserialize)]
struct ClaudeLine {
    message: Option<ClaudeMessage>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
}
#[derive(Deserialize)]
struct ClaudeMessage {
    id: Option<String>,
    usage: Option<ClaudeUsage>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct ClaudeUsage {
    input_tokens: u64,
    output_tokens: u64,
    cache_creation_input_tokens: u64,
    cache_read_input_tokens: u64,
}
#[derive(Deserialize)]
struct CodexLine {
    payload: Option<CodexPayload>,
}
#[derive(Deserialize)]
struct CodexPayload {
    #[serde(rename = "type")]
    kind: Option<String>,
    info: Option<CodexInfo>,
}
#[derive(Deserialize)]
struct CodexInfo {
    total_token_usage: Option<CodexUsage>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct CodexUsage {
    input_tokens: u64,
    cached_input_tokens: u64,
    cache_write_input_tokens: u64,
    output_tokens: u64,
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}
/// FNV-1a: persisted, so it must not depend on the std hasher implementation.
fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf29ce484222325, |h, b| {
        (h ^ b as u64).wrapping_mul(0x100000001b3)
    })
}
/// Same device and inode (or Windows file id): the file may have been appended to or moved.
fn same_file(a: &str, b: &str) -> bool {
    // Unix fingerprints start with `dev:ino`; Windows ones with the file id.
    let fields = if cfg!(unix) { 2 } else { 1 };
    let head = |s: &str| s.split(':').take(fields).collect::<Vec<_>>().join(":");
    !a.is_empty() && head(a) == head(b)
}
fn apply(format: Format, line: &[u8], state: &mut UsageState) {
    match format {
        Format::Claude => {
            if !contains(line, b"\"usage\"") {
                return;
            }
            let Ok(ClaudeLine {
                message: Some(ClaudeMessage { id, usage: Some(u) }),
                request_id,
            }) = serde_json::from_slice(line)
            else {
                return;
            };
            let usage = TokenUsage {
                input: u.input_tokens,
                output: u.output_tokens,
                cache_read: u.cache_read_input_tokens,
                cache_write: u.cache_creation_input_tokens,
            };
            let key = id.or(request_id).map_or(0, |s| hash(&s));
            if key != 0 && key == state.last_key {
                // Later blocks of the same message repeat (or finalize) its usage.
                state.usage.sub(&state.last);
            }
            state.usage.add(&usage);
            state.last_key = key;
            state.last = usage;
        }
        Format::Codex => {
            if !contains(line, b"token_count") {
                return;
            }
            let Ok(CodexLine {
                payload:
                    Some(CodexPayload {
                        kind: Some(kind),
                        info:
                            Some(CodexInfo {
                                total_token_usage: Some(u),
                            }),
                    }),
            }) = serde_json::from_slice(line)
            else {
                return;
            };
            if kind == "token_count" {
                // OpenAI input counts include cached input; split them apart.
                state.usage = TokenUsage {
                    input: u.input_tokens.saturating_sub(u.cached_input_tokens),
                    output: u.output_tokens,
                    cache_read: u.cached_input_tokens,
                    cache_write: u.cache_write_input_tokens,
                };
            }
        }
    }
}
/// Parse new complete lines since `prior`. Unchanged files are skipped, appended
/// files resume from the stored offset, and replaced files are re-read.
pub fn update(
    path: &Path,
    format: Format,
    prior: Option<&UsageState>,
) -> std::io::Result<UsageState> {
    let meta = fs::symlink_metadata(path)?;
    let identity = fingerprint(path, &meta);
    if let Some(prior) = prior.filter(|p| p.identity == identity) {
        return Ok(prior.clone());
    }
    let mut state = prior
        .filter(|p| same_file(&p.identity, &identity) && meta.len() >= p.offset)
        .cloned()
        .unwrap_or_default();
    let mut file = fs::File::open(path)?;
    file.seek(SeekFrom::Start(state.offset))?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = reader.read_until(b'\n', &mut line)?;
        // A trailing partial line is still being written; read it next time.
        if read == 0 || line.last() != Some(&b'\n') {
            break;
        }
        state.offset += read as u64;
        apply(format, &line, &mut state);
    }
    state.identity = identity;
    Ok(state)
}
/// Refresh usage for scanned sessions, attach per-session totals, and return
/// the rows that changed. Rows for files no longer present are kept, so cleanup
/// never erases tokens that were already consumed.
pub fn refresh(
    rows: &mut HashMap<String, SessionUsage>,
    sessions: &mut [Session],
    now: u64,
    cancelled: &dyn Fn() -> bool,
) -> Vec<SessionUsage> {
    let mut changed = vec![];
    let mut seen = HashSet::new();
    for session in sessions {
        let path = Path::new(&session.path);
        let Some(format) = format(&session.agent, path) else {
            continue;
        };
        session.agent = format.agent().into();
        let key = key(&session.agent, path);
        if !seen.insert(key.clone()) {
            session.tokens = rows.get(&key).map(|r| r.state.usage);
            continue;
        }
        if cancelled() {
            break;
        }
        let prior = rows.get(&key);
        let Ok(state) = update(path, format, prior.map(|r| &r.state)) else {
            session.tokens = prior.map(|r| r.state.usage);
            continue;
        };
        session.tokens = Some(state.usage);
        let row = SessionUsage {
            key: key.clone(),
            path: session.path.clone(),
            agent: session.agent.clone(),
            session_id: session.id.clone(),
            project: session.project.clone(),
            state,
            updated: now,
        };
        if prior.is_none_or(|p| p.state != row.state || p.path != row.path) {
            changed.push(row.clone());
            rows.insert(key, row);
        }
    }
    changed
}
pub fn totals<'a>(rows: impl Iterator<Item = &'a SessionUsage>) -> HashMap<String, TokenStats> {
    let mut out: HashMap<String, TokenStats> = HashMap::new();
    for row in rows {
        let stats = out.entry(row.agent.clone()).or_default();
        stats.supported = true;
        stats.sessions += 1;
        stats.usage.add(&row.state.usage);
        stats.total = stats.usage.total();
    }
    out
}
pub fn projects<'a>(rows: impl Iterator<Item = &'a SessionUsage>) -> Vec<ProjectUsage> {
    let mut out: HashMap<(String, String), ProjectUsage> = HashMap::new();
    for row in rows.filter(|r| r.state.usage.total() > 0) {
        let entry = out
            .entry((row.project.clone(), row.agent.clone()))
            .or_insert_with(|| ProjectUsage {
                project: row.project.clone(),
                agent: row.agent.clone(),
                ..Default::default()
            });
        entry.sessions += 1;
        entry.tokens.add(&row.state.usage);
    }
    let mut out: Vec<_> = out.into_values().collect();
    out.sort_by(|a, b| {
        b.tokens
            .total()
            .cmp(&a.tokens.total())
            .then_with(|| a.project.cmp(&b.project))
    });
    out.truncate(50);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn claude(id: &str, input: u64, output: u64, read: u64, write: u64) -> String {
        format!(
            r#"{{"type":"assistant","sessionId":"s","message":{{"id":"{id}","role":"assistant","content":[{{"type":"text","text":"secret prompt text"}}],"usage":{{"input_tokens":{input},"cache_creation_input_tokens":{write},"cache_read_input_tokens":{read},"output_tokens":{output},"service_tier":"standard"}}}},"requestId":"req_{id}"}}"#
        ) + "\n"
    }
    fn codex(input: u64, cached: u64, output: u64) -> String {
        format!(
            r#"{{"timestamp":"t","type":"event_msg","payload":{{"type":"token_count","info":{{"total_token_usage":{{"input_tokens":{input},"cached_input_tokens":{cached},"cache_write_input_tokens":0,"output_tokens":{output},"reasoning_output_tokens":0,"total_tokens":0}},"last_token_usage":{{"input_tokens":1}},"model_context_window":1}},"rate_limits":{{"primary":null}}}}}}"#
        ) + "\n"
    }
    fn append(path: &Path, text: &str) {
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    #[test]
    fn claude_usage_dedupes_streamed_blocks_and_resumes_across_appends() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        append(
            &path,
            &(r#"{"type":"user","message":{"role":"user","content":"mention \"usage\" here"}}"#
                .to_string()
                + "\n"
                + &claude("m1", 10, 1, 100, 5)
                + &claude("m1", 10, 7, 100, 5)
                + "not json with \"usage\"\n"),
        );
        let first = update(&path, Format::Claude, None).unwrap();
        assert_eq!(
            first.usage,
            TokenUsage {
                input: 10,
                output: 7,
                cache_read: 100,
                cache_write: 5
            }
        );
        // Unchanged file: returned as-is without reading.
        assert_eq!(update(&path, Format::Claude, Some(&first)).unwrap(), first);
        // A message split across the resume boundary is not double counted;
        // a partial trailing line is deferred.
        let tail = claude("m2", 3, 2, 0, 0);
        append(
            &path,
            &(claude("m1", 10, 9, 100, 5) + &tail[..tail.len() / 2]),
        );
        let second = update(&path, Format::Claude, Some(&first)).unwrap();
        assert_eq!(second.usage.output, 9);
        assert_eq!(second.usage.total(), 124);
        append(&path, &tail[tail.len() / 2..]);
        let third = update(&path, Format::Claude, Some(&second)).unwrap();
        assert_eq!(third.usage.total(), 129);
        assert_eq!(third.offset, fs::metadata(&path).unwrap().len());
        assert_eq!(
            update(&path, Format::Claude, None).unwrap().usage,
            third.usage
        );
    }

    #[test]
    fn codex_usage_uses_latest_cumulative_total_and_splits_cached_input() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-1.jsonl");
        append(
            &path,
            &(r#"{"type":"session_meta","payload":{"id":"x","cwd":"/p"}}"#.to_string()
                + "\n"
                + r#"{"type":"event_msg","payload":{"type":"token_count","info":null}}"#
                + "\n"
                + &codex(100, 40, 5)
                + &codex(100, 40, 5)),
        );
        let first = update(&path, Format::Codex, None).unwrap();
        assert_eq!(
            first.usage,
            TokenUsage {
                input: 60,
                output: 5,
                cache_read: 40,
                cache_write: 0
            }
        );
        append(&path, &codex(300, 200, 20));
        let second = update(&path, Format::Codex, Some(&first)).unwrap();
        assert_eq!(second.usage.total(), 320);
    }

    #[test]
    fn replaced_file_is_reparsed_from_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rollout-2.jsonl");
        append(&path, &(codex(500, 0, 50) + &codex(900, 0, 90)));
        let first = update(&path, Format::Codex, None).unwrap();
        let replacement = dir.path().join("new.jsonl");
        append(&replacement, &codex(10, 0, 1));
        fs::rename(&replacement, &path).unwrap();
        let second = update(&path, Format::Codex, Some(&first)).unwrap();
        assert_eq!(second.usage.total(), 11);
    }

    #[test]
    fn session_directories_override_project_ownership_and_keep_global_root_fallback() {
        for (owner, path, expected) in [
            (
                "claude",
                "/repo/.codex/sessions/a.jsonl",
                Some(Format::Codex),
            ),
            (
                "codex",
                "/repo/.claude/projects/a.jsonl",
                Some(Format::Claude),
            ),
            (
                "unknown",
                "/repo/.claude/projects/a.jsonl",
                Some(Format::Claude),
            ),
            ("claude", "/custom-store/a.jsonl", Some(Format::Claude)),
            ("codex", "/custom-store/a.jsonl", Some(Format::Codex)),
            ("unknown", "/repo/a.jsonl", None),
            ("claude", "/repo/.codex/config.json", None),
        ] {
            assert_eq!(format(owner, Path::new(path)), expected, "{owner}: {path}");
        }
    }

    #[test]
    fn refresh_aggregates_by_agent_and_project_and_keeps_removed_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let claude_path = dir.path().join(".claude/projects/p/a.jsonl");
        let codex_path = dir.path().join("rollout-b.jsonl");
        let other = dir.path().join("other.jsonl");
        fs::create_dir_all(claude_path.parent().unwrap()).unwrap();
        append(&claude_path, &claude("m", 1, 2, 3, 4));
        append(&codex_path, &codex(20, 10, 5));
        append(&other, &codex(20, 10, 5));
        let session = |agent: &str, path: &Path, project: &str| Session {
            id: "id".into(),
            agent: agent.into(),
            project: project.into(),
            path: path.to_string_lossy().into_owned(),
            size: 0,
            modified: 0,
            confidence: "metadata".into(),
            tokens: None,
        };
        let mut sessions = vec![
            // Project roots are labelled by owner, not by agent; the path decides.
            session("unknown", &claude_path, "/repo"),
            session("codex", &codex_path, "/repo"),
            session("gemini", &other, "/repo"),
        ];
        let mut rows = HashMap::new();
        let changed = refresh(&mut rows, &mut sessions, 1, &|| false);
        assert_eq!(changed.len(), 2);
        assert_eq!(sessions[0].tokens.unwrap().total(), 10);
        assert_eq!(sessions[0].agent, "claude");
        assert_eq!(sessions[1].tokens.unwrap().total(), 25);
        assert_eq!(sessions[2].tokens, None);
        assert!(refresh(&mut rows, &mut sessions, 2, &|| false).is_empty());
        let totals = totals(rows.values());
        assert_eq!(totals["codex"].total, 25);
        assert_eq!(totals["codex"].usage.cache_read, 10);
        assert_eq!(totals["claude"].total, 10);
        assert!(!totals.contains_key("unknown"));
        assert!(!totals.contains_key("gemini"));
        let projects = projects(rows.values());
        assert_eq!(projects.len(), 2);
        assert_eq!(projects[0].agent, "codex");
        assert_eq!(projects[1].agent, "claude");
        // Deleted session files still count towards consumed tokens.
        fs::remove_file(&codex_path).unwrap();
        sessions.remove(1);
        assert!(refresh(&mut rows, &mut sessions, 3, &|| false).is_empty());
        assert_eq!(super::totals(rows.values())["codex"].total, 25);
    }
}
