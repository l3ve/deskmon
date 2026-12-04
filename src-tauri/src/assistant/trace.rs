use chrono::{DateTime, Local, SecondsFormat, Utc};
use serde::Serialize;
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

const DIRECTORY_ERROR: &str = "无法打开 AI 对话日志目录，请检查目录权限";
const WRITE_ERROR: &str = "无法写入 AI 对话日志，请检查目录权限和可用空间";
const REDACTED: &str = "[REDACTED]";

#[derive(Default, Clone)]
pub(super) struct TraceLog(Arc<Mutex<TraceState>>);

#[derive(Default)]
struct TraceState {
    directory: Option<PathBuf>,
    enabled: bool,
    generation: u64,
    run_id: Option<u128>,
    file_names: HashMap<u64, String>,
    sequence: u64,
    error: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TraceStatus {
    pub(crate) enabled: bool,
    pub(crate) error: Option<String>,
}

#[derive(Clone)]
pub(super) struct TraceContext {
    log: TraceLog,
    scope_id: u64,
    turn_id: Option<u64>,
    request_id: Option<u64>,
    compaction_id: Option<u64>,
    secret: Option<Arc<str>>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TraceEvent<'a> {
    schema_version: u8,
    timestamp: String,
    sequence: u64,
    session_id: &'a str,
    turn_id: Option<u64>,
    request_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compaction_id: Option<u64>,
    #[serde(rename = "type")]
    kind: &'static str,
    data: Value,
}

impl TraceLog {
    pub(super) fn configure(&self, directory: Option<PathBuf>, enabled: bool) {
        let mut state = self.lock();
        if state.directory != directory || state.enabled != enabled {
            state.directory = directory;
            state.enabled = enabled;
            state.generation = state.generation.wrapping_add(1);
            state.error = None;
        }
    }

    pub(super) fn set_enabled(&self, enabled: bool) {
        let mut state = self.lock();
        if state.enabled != enabled {
            state.enabled = enabled;
            state.generation = state.generation.wrapping_add(1);
            state.error = None;
        }
    }

    pub(super) fn prepare_directory(&self) -> Result<PathBuf, String> {
        let state = self.lock();
        let directory = state.directory.as_ref().ok_or(DIRECTORY_ERROR)?;
        storage::open_directory(directory).map_err(|_| DIRECTORY_ERROR)?;
        Ok(directory.clone())
    }

    pub(super) fn status(&self) -> TraceStatus {
        let state = self.lock();
        TraceStatus {
            enabled: state.enabled,
            error: state.error.map(str::to_owned),
        }
    }

    pub(super) fn scope(&self, scope_id: u64) -> TraceContext {
        TraceContext {
            log: self.clone(),
            scope_id,
            turn_id: None,
            request_id: None,
            compaction_id: None,
            secret: None,
        }
    }

    fn lock(&self) -> MutexGuard<'_, TraceState> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TraceState {
    fn append(
        &mut self,
        context: &TraceContext,
        kind: &'static str,
        data: Value,
        timestamp: DateTime<Utc>,
    ) -> Result<(), &'static str> {
        let path = self.directory.as_ref().ok_or(DIRECTORY_ERROR)?;
        let directory = storage::open_directory(path).map_err(|_| DIRECTORY_ERROR)?;
        let run_id = self.run_id.get_or_insert_with(rand::random);
        let session_id = format!("{run_id:032x}-{}", context.scope_id);
        let sequence = self.sequence.checked_add(1).ok_or(WRITE_ERROR)?;
        let event = TraceEvent {
            schema_version: 1,
            timestamp: timestamp.to_rfc3339_opts(SecondsFormat::Millis, true),
            sequence,
            session_id: &session_id,
            turn_id: context.turn_id,
            request_id: context.request_id,
            compaction_id: context.compaction_id,
            kind,
            data,
        };
        let mut line = serde_json::to_vec(&event).map_err(|_| WRITE_ERROR)?;
        line.push(b'\n');
        let file_name = self.file_names.entry(context.scope_id).or_insert_with(|| {
            let started_at = timestamp.with_timezone(&Local);
            format!(
                "ai-log-{}-{session_id}.jsonl",
                started_at.format("%Y%m%d%H%M")
            )
        });
        storage::append(&directory, file_name, &line).map_err(|_| WRITE_ERROR)?;
        self.sequence = sequence;
        Ok(())
    }
}

impl TraceContext {
    pub(super) fn turn(&self, turn_id: u64) -> Self {
        Self {
            turn_id: Some(turn_id),
            request_id: None,
            ..self.clone()
        }
    }

    pub(super) fn request(&self, request_id: u64) -> Self {
        Self {
            request_id: Some(request_id),
            ..self.clone()
        }
    }

    pub(super) fn compaction(&self, compaction_id: u64) -> Self {
        Self {
            compaction_id: Some(compaction_id),
            ..self.clone()
        }
    }

    pub(super) fn with_secret(&self, secret: &str) -> Self {
        if secret.is_empty() {
            return self.clone();
        }
        Self {
            secret: Some(Arc::from(secret)),
            ..self.clone()
        }
    }

    pub(super) fn record(&self, kind: &'static str, payload: impl FnOnce() -> Value) {
        let generation = {
            let state = self.log.lock();
            if !state.enabled {
                return;
            }
            state.generation
        };
        let mut data = payload();
        redact_value(&mut data, self.secret.as_deref());

        let mut state = self.log.lock();
        // A toggle may happen while the event payload is being built.
        if state.enabled && state.generation == generation {
            state.error = state.append(self, kind, data, Utc::now()).err();
        }
    }
}

fn redact_value(value: &mut Value, secret: Option<&str>) {
    match value {
        Value::String(text) => {
            if let Cow::Owned(redacted) = redact_text(text, secret) {
                *text = redacted;
            }
        }
        Value::Array(values) => {
            for value in values {
                redact_value(value, secret);
            }
        }
        Value::Object(fields) => {
            fields.retain(|name, value| {
                if credential_field(name) || matches!(redact_text(name, secret), Cow::Owned(_)) {
                    return false;
                }
                redact_value(value, secret);
                true
            });
        }
        _ => {}
    }
}

fn credential_field(name: &str) -> bool {
    let name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect();
    matches!(
        name.as_str(),
        "authorization"
            | "proxyauthorization"
            | "apikey"
            | "xapikey"
            | "deepseekapikey"
            | "accesstoken"
            | "refreshtoken"
            | "idtoken"
            | "bearertoken"
            | "clientsecret"
            | "password"
            | "passwd"
            | "credential"
            | "credentials"
            | "cookie"
            | "setcookie"
    )
}

fn redact_text<'a>(text: &'a str, secret: Option<&str>) -> Cow<'a, str> {
    let text = match secret {
        Some(secret) if text.contains(secret) => Cow::Owned(text.replace(secret, REDACTED)),
        _ => Cow::Borrowed(text),
    };
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut copied_until = 0;
    let mut output = String::new();
    while index < bytes.len() {
        if let Some((start, end)) = token_at(bytes, index) {
            output.push_str(&text[copied_until..start]);
            output.push_str(REDACTED);
            copied_until = end;
            index = end;
        } else {
            index += 1;
        }
    }
    if copied_until == 0 {
        return text;
    }
    output.push_str(&text[copied_until..]);
    Cow::Owned(output)
}

fn token_at(bytes: &[u8], index: usize) -> Option<(usize, usize)> {
    let rest = &bytes[index..];
    if !matches!(rest[0], b's' | b'b' | b'B') || index > 0 && is_key_character(&bytes[index - 1]) {
        return None;
    }
    if let Some(suffix) = rest.strip_prefix(b"sk-") {
        let length = suffix
            .iter()
            .take_while(|byte| is_key_character(byte))
            .count();
        return (length >= 16).then_some((index, index + 3 + length));
    }
    let prefix = rest.get(..6)?;
    if !prefix.eq_ignore_ascii_case(b"Bearer") {
        return None;
    }
    let after = &rest[6..];
    let spaces = after
        .iter()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    if spaces == 0 {
        return None;
    }
    let length = after[spaces..]
        .iter()
        .take_while(|byte| {
            is_key_character(byte) || matches!(byte, b'.' | b'~' | b'+' | b'/' | b'=')
        })
        .count();
    let start = index + 6 + spaces;
    (length >= 8).then_some((start, start + length))
}

fn is_key_character(byte: &u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

#[cfg(target_os = "macos")]
mod storage {
    use std::{
        ffi::CString,
        fs::{DirBuilder, File, Metadata, OpenOptions},
        io::{self, Write},
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
        path::Path,
    };

    pub(super) fn open_directory(path: &Path) -> io::Result<File> {
        DirBuilder::new().recursive(true).mode(0o700).create(path)?;
        let directory = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(path)?;
        check_private(&directory.metadata()?)?;
        Ok(directory)
    }

    pub(super) fn append(directory: &File, name: &str, line: &[u8]) -> io::Result<()> {
        let name = CString::new(name)?;
        let descriptor = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY
                    | libc::O_APPEND
                    | libc::O_CREAT
                    | libc::O_CLOEXEC
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK,
                0o600 as libc::c_int,
            )
        };
        if descriptor < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut file = unsafe { File::from_raw_fd(descriptor) };
        let metadata = file.metadata()?;
        check_private(&metadata)?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        // Writing directly to the file leaves no userspace buffer on normal app exit.
        if let Err(error) = file.write_all(line) {
            let _ = file.set_len(metadata.len());
            return Err(error);
        }
        Ok(())
    }

    fn check_private(metadata: &Metadata) -> io::Result<()> {
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.mode() & 0o077 != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(())
    }
}

#[cfg(not(target_os = "macos"))]
mod storage {
    use std::{fs::File, io, path::Path};

    pub(super) fn open_directory(_: &Path) -> io::Result<File> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub(super) fn append(_: &File, _: &str, _: &[u8]) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::{fs, path::Path};

    #[test]
    fn disabled_trace_leaves_the_filesystem_and_payload_untouched() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("logs");
        let log = TraceLog::default();
        assert!(!log.status().enabled);

        log.configure(Some(directory.clone()), false);
        log.scope(0)
            .record("disabled", || panic!("trace evaluated while off"));

        assert!(!directory.exists());
        assert!(log.status().error.is_none());
    }

    #[test]
    fn enabled_trace_preserves_order_and_resumes_the_same_file_after_a_toggle() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("logs");
        let log = TraceLog::default();
        log.configure(Some(directory.clone()), true);
        let scope = log.scope(0);
        assert!(log.status().enabled);
        assert!(!directory.exists());

        scope.record("start", || json!({"text": "line 1\nline 2"}));
        log.set_enabled(false);
        scope.record("disabled", || panic!("trace evaluated while off"));
        log.set_enabled(true);
        scope.turn(7).request(9).record("chunk", || json!("字"));

        let (path, events) = read_trace(&directory);
        assert_eq!(events.len(), 2);
        let first_event_time =
            DateTime::parse_from_rfc3339(events[0]["timestamp"].as_str().unwrap())
                .unwrap()
                .with_timezone(&Local);
        let session_id = events[0]["sessionId"].as_str().unwrap();
        assert_eq!(
            path.file_name().unwrap().to_str().unwrap(),
            format!(
                "ai-log-{}-{session_id}.jsonl",
                first_event_time.format("%Y%m%d%H%M")
            )
        );
        assert_eq!(events[0]["schemaVersion"], 1);
        assert_eq!(events[0]["sequence"], 1);
        assert_eq!(events[1]["sequence"], 2);
        assert_eq!(events[0]["sessionId"], events[1]["sessionId"]);
        assert_eq!(events[0]["turnId"], Value::Null);
        assert_eq!(events[0]["requestId"], Value::Null);
        assert_eq!(events[1]["turnId"], 7);
        assert_eq!(events[1]["requestId"], 9);
        assert_eq!(events[0]["type"], "start");
        assert_eq!(events[0]["data"], json!({"text": "line 1\nline 2"}));
        assert!(events[0]["timestamp"].as_str().unwrap().ends_with('Z'));
    }

    #[test]
    fn trace_keeps_the_first_file_name_across_minutes() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("logs");
        let log = TraceLog::default();
        log.configure(Some(directory.clone()), true);
        let scope = log.scope(0);
        let first_time = "2026-11-30T08:04:00Z".parse::<DateTime<Utc>>().unwrap();
        let later_time = first_time + chrono::TimeDelta::minutes(1);

        let mut state = log.lock();
        state
            .append(&scope, "start", Value::Null, first_time)
            .unwrap();
        state
            .append(&scope, "next", Value::Null, later_time)
            .unwrap();

        let (_, events) = read_trace(&directory);
        assert_eq!(events.len(), 2);
        assert_eq!(events[1]["timestamp"], "2026-11-30T08:05:00.000Z");
    }

    #[test]
    fn new_scopes_and_runs_do_not_append_to_another_conversation() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("logs");

        let log = TraceLog::default();
        log.configure(Some(directory.clone()), true);
        log.scope(0).record("scope-one", || Value::Null);
        assert!(log.status().error.is_none());
        log.scope(1).record("scope-two", || Value::Null);

        let restarted = TraceLog::default();
        restarted.configure(Some(directory.clone()), true);
        restarted.scope(0).record("new-run", || Value::Null);

        let mut identifiers = std::collections::HashSet::new();
        let mut sequences = std::collections::HashMap::new();
        for entry in fs::read_dir(directory).unwrap() {
            let events = read_events(&entry.unwrap().path());
            assert_eq!(events.len(), 1);
            assert!(identifiers.insert(events[0]["sessionId"].as_str().unwrap().to_owned()));
            sequences.insert(
                events[0]["type"].as_str().unwrap().to_owned(),
                events[0]["sequence"].as_u64().unwrap(),
            );
        }
        assert_eq!(
            sequences,
            [
                ("scope-one".into(), 1),
                ("scope-two".into(), 2),
                ("new-run".into(), 1)
            ]
            .into()
        );
    }

    #[test]
    fn log_removes_sensitive_fields_and_redacts_credentials_inside_strings() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("logs");
        let log = TraceLog::default();
        log.configure(Some(directory.clone()), true);
        log.scope(0)
            .with_secret("private-operator-key")
            .record("response", || {
                json!({
                    "Authorization": "short",
                    "nested": [
                        {"api_key": "short", "accessToken": "short", "max_tokens": 16},
                        "path/任务-sk-draft.md",
                        "contains private-operator-key and sk-1234567890123456",
                        "authorization: bEaReR abc.XYZ-123456+/=, 后续",
                    ]
                })
            });

        let (_, events) = read_trace(&directory);
        let data = &events[0]["data"];
        assert!(data.get("Authorization").is_none());
        assert_eq!(
            data["nested"],
            json!([
                {"max_tokens": 16},
                "path/任务-sk-draft.md",
                "contains [REDACTED] and [REDACTED]",
                "authorization: bEaReR [REDACTED], 后续"
            ])
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn log_directory_and_file_are_private_and_symlink_replacements_are_rejected() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("logs");
        let log = TraceLog::default();
        log.configure(Some(directory.clone()), true);
        assert_eq!(log.prepare_directory().unwrap(), directory);
        let scope = log.scope(0);
        scope.record("before", || Value::Null);
        let (path, _) = read_trace(&directory);
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );

        fs::remove_file(&path).unwrap();
        let target = root.path().join("other-file");
        fs::write(&target, "untouched").unwrap();
        symlink(&target, &path).unwrap();
        scope.record("after", || Value::Null);
        assert_eq!(fs::read_to_string(&target).unwrap(), "untouched");
        assert!(log.status().error.is_some());

        fs::remove_file(&path).unwrap();
        scope.record("recovered", || Value::Null);
        assert_eq!(read_events(&path)[0]["type"], "recovered");
        assert!(log.status().error.is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn log_refuses_a_symlink_to_the_trace_directory() {
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir_in(root.path()).unwrap();
        let directory = root.path().join("logs");
        symlink(target.path(), &directory).unwrap();
        let log = TraceLog::default();
        log.configure(Some(directory), true);

        log.scope(0).record("unsafe", || Value::Null);

        assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);
        assert!(log.status().error.is_some());
    }

    fn read_trace(directory: &Path) -> (PathBuf, Vec<Value>) {
        let files = fs::read_dir(directory)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        assert_eq!(files.len(), 1);
        let path = files[0].path();
        assert_eq!(path.extension().unwrap(), "jsonl");
        let events = read_events(&path);
        (path, events)
    }

    fn read_events(path: &Path) -> Vec<Value> {
        let content = fs::read_to_string(path).unwrap();
        assert!(content.ends_with('\n'));
        content
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}
