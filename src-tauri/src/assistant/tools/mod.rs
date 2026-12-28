#[cfg(target_os = "macos")]
mod bash;
mod directories;
mod files;
mod paths;
pub(in crate::assistant) mod reminders;
pub(in crate::assistant) mod web_search;

pub(super) use files::{
    attachment_edit, attachment_edit_definition, attachment_read, can_apply_attachment_edit,
    read_attachment_text, try_edit_attachment, AttachmentEdit, AttachmentEditError, TextSnapshot,
};

use super::{
    approval::ApprovalPreview,
    permissions::{Authorization, PermissionRequest, PermissionRequirement},
};
use crate::model::{ToolCall, ToolDefinition};
use std::{borrow::Borrow, collections::HashSet, future::Future, pin::Pin, sync::Arc};
use tokio_util::sync::CancellationToken;

pub(super) const CANCELLED: &str = "已停止回复";
struct ExecutionContext {
    cancel: CancellationToken,
    permission_cancel: CancellationToken,
    full_access: bool,
}
#[derive(Debug)]
pub(super) struct Output {
    pub(super) model: String,
    pub(super) web_search: Option<web_search::Display>,
}

impl From<String> for Output {
    fn from(model: String) -> Self {
        Self {
            model,
            web_search: None,
        }
    }
}

type ToolFuture = Pin<Box<dyn Future<Output = Result<Output, String>> + Send>>;

// Each implementation owns its arguments, permission declaration and execution.
// The tool entry has no resource-specific fields or preparation rules.
trait Tool<R>: Send + Sync {
    fn definition(&self) -> &ToolDefinition;
    fn prepare(&self, arguments: &str) -> Result<Box<dyn PreparedOperation<R>>, String>;
}
trait PreparedOperation<R>: Send {
    fn permission_requirement(&self) -> R;
    fn preview(&self) -> ApprovalPreview {
        ApprovalPreview::None
    }
    fn approval_denied(&self) {}
    fn waits_for_cleanup(&self) -> bool {
        false
    }
    fn execute(self: Box<Self>, context: ExecutionContext) -> ToolFuture;
}
struct PreparedInvocation<R> {
    tool_name: &'static str,
    operation: Box<dyn PreparedOperation<R>>,
}
impl<R> PreparedInvocation<R> {
    fn permission_request(&self, invocation_id: &str) -> PermissionRequest<R> {
        PermissionRequest {
            invocation_id: invocation_id.into(),
            tool_name: self.tool_name.into(),
            requirement: self.operation.permission_requirement(),
        }
    }
}
struct Registry<R> {
    tools: Vec<Box<dyn Tool<R>>>,
}
impl<R> Registry<R> {
    fn new(tools: Vec<Box<dyn Tool<R>>>) -> Result<Self, &'static str> {
        let mut names = HashSet::new();
        for tool in &tools {
            if tool.definition().name.is_empty() || !names.insert(tool.definition().name) {
                return Err("工具名为空或重复注册");
            }
        }
        Ok(Self { tools })
    }
    fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .iter()
            .map(|tool| {
                let definition = tool.definition();
                ToolDefinition {
                    name: definition.name,
                    description: definition.description,
                    parameters: definition.parameters.clone(),
                }
            })
            .collect()
    }
    fn prepare(&self, call: &ToolCall) -> Result<PreparedInvocation<R>, String> {
        let tool = self
            .tools
            .iter()
            .find(|tool| tool.definition().name == call.name)
            .ok_or("此工具未注册")?;
        Ok(PreparedInvocation {
            tool_name: tool.definition().name,
            operation: tool.prepare(&call.arguments)?,
        })
    }
}
fn builtin_registry(web_search: Option<&web_search::Turn>) -> Registry<PermissionRequirement> {
    let mut tools = files::tools();
    tools.push(directories::tool());
    #[cfg(target_os = "macos")]
    tools.push(bash::tool());
    if let Some(web_search) = web_search {
        tools.push(web_search.tool());
    }
    Registry::new(tools).expect("built-in tool names must be unique")
}
pub(super) fn execute_sample_file(
    workspace: &tempfile::TempDir,
    name: &str,
    arguments: &str,
    cancel: &CancellationToken,
) -> Result<String, &'static str> {
    let root = workspace
        .path()
        .canonicalize()
        .map_err(|_| "验证工作区不可用")?;
    let value: serde_json::Value =
        serde_json::from_str(arguments).map_err(|_| "验证参数无法读取")?;
    let path = std::path::Path::new(value["path"].as_str().ok_or("缺少验证文件路径")?);
    let path = path.canonicalize().map_err(|_| "验证文件不可用")?;
    if path.parent() != Some(root.as_path()) {
        return Err("验证文件超出样本工作区");
    }
    files::execute_sample(name, arguments, cancel)
}

pub(super) fn definitions() -> Vec<ToolDefinition> {
    let mut definitions = builtin_registry(None).definitions();
    definitions.extend(reminders::definitions());
    definitions
}

// This gate belongs to the tool execution use case. Its context supplies a
// policy result; application state access and UI delivery stay outside.
pub(super) struct Authorized {
    pub(super) validity: CancellationToken,
    full_access: bool,
}

pub(super) async fn authorize_tool<R, F, Fut>(
    request: PermissionRequest<R>,
    request_authorization: F,
) -> Result<Authorized, String>
where
    F: FnOnce(PermissionRequest<R>) -> Fut,
    Fut: std::future::Future<Output = Result<Authorization, String>>,
{
    wait_for_authorization(request, request_authorization)
        .await
        .map_err(Into::into)
}

enum AuthorizationFailure {
    Denied,
    Other(String),
}

impl From<AuthorizationFailure> for String {
    fn from(error: AuthorizationFailure) -> Self {
        match error {
            AuthorizationFailure::Denied => "用户拒绝了这次工具操作，请按用户决定继续".into(),
            AuthorizationFailure::Other(message) => message,
        }
    }
}

async fn wait_for_authorization<R, F, Fut>(
    request: PermissionRequest<R>,
    request_authorization: F,
) -> Result<Authorized, AuthorizationFailure>
where
    F: FnOnce(PermissionRequest<R>) -> Fut,
    Fut: Future<Output = Result<Authorization, String>>,
{
    let Authorization {
        validity,
        decision,
        full_access,
    } = request_authorization(request)
        .await
        .map_err(AuthorizationFailure::Other)?;
    if let Some(receiver) = decision {
        let allowed = receiver
            .await
            .map_err(|_| AuthorizationFailure::Other("这条授权请求已失效".into()))?;
        if !allowed {
            return Err(AuthorizationFailure::Denied);
        }
    }
    if validity.is_cancelled() {
        return Err(AuthorizationFailure::Other("工具授权已撤销".into()));
    }
    Ok(Authorized {
        validity,
        full_access,
    })
}

#[cfg(test)]
pub(super) async fn execute_call<P, F, Fut>(
    call: &ToolCall,
    cancel: &CancellationToken,
    present: P,
    request_authorization: F,
) -> Result<String, String>
where
    P: FnOnce(&str, ApprovalPreview) -> Result<(), String>,
    F: FnOnce(PermissionRequest) -> Fut,
    Fut: Future<Output = Result<Authorization, String>>,
{
    BuiltinTools::new(None)
        .execute(call, cancel, present, request_authorization)
        .await
        .map(|output| output.model)
}

pub(super) struct BuiltinTools(Arc<Registry<PermissionRequirement>>);

impl BuiltinTools {
    pub(super) fn new(web_search: Option<&web_search::Turn>) -> Self {
        Self(Arc::new(builtin_registry(web_search)))
    }

    pub(super) async fn execute<P, F, Fut>(
        &self,
        call: &ToolCall,
        cancel: &CancellationToken,
        present: P,
        request_authorization: F,
    ) -> Result<Output, String>
    where
        P: FnOnce(&str, ApprovalPreview) -> Result<(), String>,
        F: FnOnce(PermissionRequest) -> Fut,
        Fut: Future<Output = Result<Authorization, String>>,
    {
        execute_with_registry(self.0.clone(), call, cancel, present, request_authorization).await
    }
}

async fn execute_with_registry<R, P, F, Fut>(
    registry: impl Borrow<Registry<R>> + Send + 'static,
    call: &ToolCall,
    cancel: &CancellationToken,
    present: P,
    request_authorization: F,
) -> Result<Output, String>
where
    R: Send + 'static,
    P: FnOnce(&str, ApprovalPreview) -> Result<(), String>,
    F: FnOnce(PermissionRequest<R>) -> Fut,
    Fut: Future<Output = Result<Authorization, String>>,
{
    if cancel.is_cancelled() {
        return Err(CANCELLED.into());
    }
    let invocation_id = call.id.clone();
    let call = call.clone();
    let worker = tauri::async_runtime::spawn_blocking(move || registry.borrow().prepare(&call));
    let prepared = tokio::select! {
        biased;
        _=cancel.cancelled()=>return Err(CANCELLED.into()),
        result=worker=>result.map_err(|_|"无法准备工具操作")??,
    };
    let request = prepared.permission_request(&invocation_id);
    present(&invocation_id, prepared.operation.preview())?;
    let decision = tokio::select! {
        biased;
        _=cancel.cancelled()=>return Err(CANCELLED.into()),
        result=wait_for_authorization(request, request_authorization)=>result,
    };
    if matches!(decision, Err(AuthorizationFailure::Denied)) {
        prepared.operation.approval_denied();
    }
    let authorized = decision?;
    let operation = prepared.operation;
    let permission_cancel = authorized.validity;
    let execution_cancel = cancel.child_token();
    let waits_for_cleanup = operation.waits_for_cleanup();
    let execution = operation.execute(ExecutionContext {
        cancel: execution_cancel.clone(),
        permission_cancel: permission_cancel.clone(),
        full_access: authorized.full_access,
    });
    // Process operations observe both tokens themselves and reap their
    // children before completing the tool call.
    if waits_for_cleanup {
        return execution.await;
    }
    tokio::select! {
        biased;
        _=cancel.cancelled()=>{execution_cancel.cancel();Err(CANCELLED.into())},
        _=permission_cancel.cancelled()=>{execution_cancel.cancel();Err("工具授权已撤销".into())},
        result=execution=>result,
    }
}

#[cfg(test)]
pub(super) fn execute(name: &str, arguments: &str) -> Result<String, &'static str> {
    files::execute_default(name, arguments)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::fs;
    const READ_FILE: &str = "read_file";

    #[cfg(target_os = "macos")]
    #[test]
    fn bash_is_advertised_as_a_builtin_tool() {
        let bash = definitions()
            .into_iter()
            .find(|tool| tool.name == "run_bash")
            .unwrap();
        assert_eq!(bash.parameters["required"], json!(["command", "cwd"]));
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn bash_waits_for_permission_and_runs_in_the_requested_directory_after_approval() {
        let directory = tempfile::tempdir().unwrap();
        let marker = directory.path().join("marker");
        let call = ToolCall {
            id: "bash-approval-test".into(),
            name: "run_bash".into(),
            arguments: json!({
                "command":"printf approved > marker; printf done",
                "cwd": directory.path(),
                "directories":[{"path":directory.path(),"access":"write"}],
            })
            .to_string(),
        };
        let (started, waiting) = tokio::sync::oneshot::channel();
        let (approve, decision) = tokio::sync::oneshot::channel();
        let cancel = CancellationToken::new();
        let operation = execute_call(
            &call,
            &cancel,
            |_, preview| {
                assert!(matches!(preview, ApprovalPreview::Bash { .. }));
                Ok(())
            },
            |request| async move {
                assert!(matches!(
                    request.requirement,
                    PermissionRequirement::Bash(_)
                ));
                started.send(()).unwrap();
                Ok(Authorization {
                    validity: CancellationToken::new(),
                    decision: Some(decision),
                    full_access: false,
                })
            },
        );
        let approval = async {
            waiting.await.unwrap();
            assert!(!marker.exists());
            approve.send(true).unwrap();
        };
        let (result, _) = tokio::join!(operation, approval);
        let output: Value = serde_json::from_str(&result.unwrap()).unwrap();
        assert_eq!(output["exitCode"], 0);
        assert_eq!(output["stdout"], "done");
        assert_eq!(fs::read_to_string(marker).unwrap(), "approved");
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn denied_bash_never_spawns_a_process() {
        let directory = tempfile::tempdir().unwrap();
        let call = ToolCall {
            id: "bash-denial-test".into(),
            name: "run_bash".into(),
            arguments: json!({
                "command":"printf denied > marker",
                "cwd": directory.path(),
                "directories":[{"path":directory.path(),"access":"write"}],
            })
            .to_string(),
        };
        let result = execute_call(
            &call,
            &CancellationToken::new(),
            |_, _| Ok(()),
            |_| async { Err("用户拒绝".into()) },
        )
        .await;
        assert_eq!(result.unwrap_err(), "用户拒绝");
        assert!(!directory.path().join("marker").exists());
    }

    #[tokio::test]
    async fn read_dir_lists_one_level_through_the_authorization_gate() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("notes.txt"), "secret body").unwrap();
        fs::create_dir(dir.path().join("child")).unwrap();
        fs::write(dir.path().join("child/nested.txt"), "nested secret").unwrap();
        fs::write(dir.path().join(".hidden"), "hidden body").unwrap();
        let call = ToolCall {
            id: "directory_1".into(),
            name: "read_dir".into(),
            arguments: json!({"path":dir.path()}).to_string(),
        };
        let result = execute_call(
            &call,
            &CancellationToken::new(),
            |_, _| Ok(()),
            |request| async move {
                assert_eq!(request.tool_name, "read_dir");
                Ok(Authorization {
                    validity: CancellationToken::new(),
                    full_access: false,
                    decision: None,
                })
            },
        )
        .await
        .unwrap();
        let listing: Value = serde_json::from_str(&result).unwrap();
        let entries = listing["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["name"], ".hidden");
        assert_eq!(entries[1]["type"], "directory");
        assert_eq!(entries[2]["type"], "file");
        assert_eq!(
            entries[2]["path"],
            json!(dir.path().canonicalize().unwrap().join("notes.txt"))
        );
        assert_eq!(listing["truncated"], false);
        assert!(!result.contains("secret"));
    }

    #[tokio::test]
    async fn read_dir_denial_never_enters_execution() {
        let dir = tempfile::tempdir().unwrap();
        let call = ToolCall {
            id: "directory_denied".into(),
            name: "read_dir".into(),
            arguments: json!({"path":dir.path()}).to_string(),
        };
        let result = execute_call(
            &call,
            &CancellationToken::new(),
            |_, _| Ok(()),
            |_| async { Err("test permission denied".into()) },
        )
        .await;
        assert_eq!(result.unwrap_err(), "test permission denied");
    }

    #[tokio::test]
    async fn read_dir_rechecks_the_approved_directory_identity() {
        let parent = tempfile::tempdir().unwrap();
        let path = parent.path().join("target");
        fs::create_dir(&path).unwrap();
        let call = ToolCall {
            id: "replaced".into(),
            name: "read_dir".into(),
            arguments: json!({"path":path}).to_string(),
        };
        let result = execute_call(
            &call,
            &CancellationToken::new(),
            |_, _| Ok(()),
            |_| async {
                fs::rename(&path, parent.path().join("old")).unwrap();
                fs::create_dir(&path).unwrap();
                fs::write(path.join("new-secret"), "body").unwrap();
                Ok(Authorization {
                    validity: CancellationToken::new(),
                    full_access: false,
                    decision: None,
                })
            },
        )
        .await;
        assert!(result.unwrap_err().contains("目录已变化"));
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    enum CapturePermission {
        Screen,
    }
    struct CaptureTool {
        definition: ToolDefinition,
        executions: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    struct PreparedCapture {
        executions: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }
    impl Tool<CapturePermission> for CaptureTool {
        fn definition(&self) -> &ToolDefinition {
            &self.definition
        }
        fn prepare(
            &self,
            arguments: &str,
        ) -> Result<Box<dyn PreparedOperation<CapturePermission>>, String> {
            assert_eq!(serde_json::from_str::<Value>(arguments).unwrap(), json!({}));
            Ok(Box::new(PreparedCapture {
                executions: self.executions.clone(),
            }))
        }
    }
    impl PreparedOperation<CapturePermission> for PreparedCapture {
        fn permission_requirement(&self) -> CapturePermission {
            CapturePermission::Screen
        }
        fn execute(self: Box<Self>, _context: ExecutionContext) -> ToolFuture {
            Box::pin(async move {
                self.executions
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("test capture".to_owned().into())
            })
        }
    }
    fn capture_registry(
        executions: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) -> Registry<CapturePermission> {
        Registry::new(vec![Box::new(CaptureTool {
            definition: ToolDefinition {
                name: "capture_test",
                description: "test only, no path",
                parameters: json!({"type":"object"}),
            },
            executions,
        })])
        .unwrap()
    }
    #[test]
    fn registry_rejects_duplicate_names_instead_of_dispatching_a_different_tool() {
        use std::sync::{atomic::AtomicUsize, Arc};
        let executions = Arc::new(AtomicUsize::new(0));
        let mut tools = capture_registry(executions.clone()).tools;
        tools.extend(capture_registry(executions).tools);
        assert!(Registry::new(tools).is_err());
    }

    #[tokio::test]
    async fn pathless_tool_uses_its_own_requirement_and_waits_before_execution() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let executions = Arc::new(AtomicUsize::new(0));
        let registry = capture_registry(executions.clone());
        let call = ToolCall {
            id: "capture_1".into(),
            name: "capture_test".into(),
            arguments: "{}".into(),
        };
        let (approve, approval) = tokio::sync::oneshot::channel();
        let (requested, request) = tokio::sync::oneshot::channel();
        let cancel = CancellationToken::new();
        let execute = execute_with_registry(
            registry,
            &call,
            &cancel,
            |_, preview| {
                assert_eq!(preview, ApprovalPreview::None);
                Ok(())
            },
            |request| async move {
                assert_eq!(request.tool_name, "capture_test");
                assert_eq!(request.requirement, CapturePermission::Screen);
                requested.send(()).unwrap();
                Ok(Authorization {
                    validity: CancellationToken::new(),
                    full_access: false,
                    decision: Some(approval),
                })
            },
        );
        let decide = async {
            request.await.unwrap();
            assert_eq!(executions.load(Ordering::SeqCst), 0);
            approve.send(true).unwrap();
        };
        let (result, _) = tokio::join!(execute, decide);
        assert_eq!(result.unwrap().model, "test capture");
        assert_eq!(executions.load(Ordering::SeqCst), 1);
    }
    #[tokio::test]
    async fn denied_or_revoked_pathless_tools_never_execute_and_unknown_names_fail() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };
        let executions = Arc::new(AtomicUsize::new(0));
        let call = ToolCall {
            id: "capture_1".into(),
            name: "capture_test".into(),
            arguments: "{}".into(),
        };
        let cancel = CancellationToken::new();
        let denied = execute_with_registry(
            capture_registry(executions.clone()),
            &call,
            &cancel,
            |_, _| Ok(()),
            |_| async { Err("denied".into()) },
        )
        .await;
        assert_eq!(denied.unwrap_err(), "denied");
        let token = CancellationToken::new();
        token.cancel();
        assert!(execute_with_registry(
            capture_registry(executions.clone()),
            &call,
            &cancel,
            |_, _| Ok(()),
            |_| async {
                Ok(Authorization {
                    validity: token,
                    full_access: false,
                    decision: None,
                })
            }
        )
        .await
        .is_err());
        let call = ToolCall {
            name: "missing".into(),
            ..call
        };
        assert!(execute_with_registry(
            capture_registry(executions.clone()),
            &call,
            &cancel,
            |_, _| panic!("must not present"),
            |_| async { panic!("must not authorize") }
        )
        .await
        .unwrap_err()
        .contains("未注册"));
        assert_eq!(executions.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn tool_entry_waits_for_policy_approval_and_handles_denial_or_expiration() {
        use super::super::permissions::{ApprovalDecision, Permissions, ToolPermissions};
        use std::sync::{Arc, Mutex};
        for decision in [
            Some(ApprovalDecision::Once),
            Some(ApprovalDecision::Deny),
            None,
        ] {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("notes.txt");
            fs::write(&path, "body").unwrap();
            let call = ToolCall {
                id: "call_read".into(),
                name: READ_FILE.into(),
                arguments: json!({"path":path}).to_string(),
            };
            let policy = Arc::new(Mutex::new(Permissions::default()));
            let checked = policy.clone();
            let (requested, request) = tokio::sync::oneshot::channel();
            let cancel = CancellationToken::new();
            let execution = execute_call(
                &call,
                &cancel,
                |_, _| Ok(()),
                move |request| async move {
                    let (authorization, id) = {
                        let mut policy = checked.lock().unwrap();
                        let authorization =
                            policy.authorize(1, request, &ToolPermissions::default())?;
                        (authorization, policy.pending().unwrap().id)
                    };
                    requested.send(id).unwrap();
                    Ok(authorization)
                },
            );
            let decide = async {
                let id = request.await.unwrap();
                match decision {
                    Some(decision) => policy.lock().unwrap().resolve(id, decision, None).unwrap(),
                    None => policy.lock().unwrap().cancel_pending(),
                }
            };
            let (result, _) = tokio::join!(execution, decide);
            match decision {
                Some(ApprovalDecision::Once) => assert_eq!(result.unwrap(), "body"),
                Some(ApprovalDecision::Deny) => assert!(result.unwrap_err().contains("用户拒绝")),
                None => assert!(result.unwrap_err().contains("已失效")),
                _ => unreachable!(),
            }
        }
    }
}
