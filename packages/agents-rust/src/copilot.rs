//! Explicit GitHub Copilot SDK adapter. No runtime is started until a host operation.
use crate::types::*;
use async_trait::async_trait;
use copilot_sdk::{
    self as sdk,
    handler::{PermissionHandler, PermissionResult, UserInputHandler, UserInputResponse},
};
use futures_util::FutureExt;
#[cfg(test)]
use serde_json::json;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};
use tokio::sync::{oneshot, watch, Mutex, OnceCell};

#[derive(Clone)]
struct Turn {
    id: String,
    sink: EventSink,
    stop: watch::Sender<bool>,
}
struct Pending {
    session: String,
    question: Option<Question>,
    reply: oneshot::Sender<InteractionResponse>,
}
#[derive(Default)]
struct Hub {
    turns: HashMap<String, Turn>,
    pending: HashMap<String, Pending>,
    decline_approvals: HashSet<String>,
}
struct Handlers(Arc<Mutex<Hub>>);
impl Handlers {
    async fn ask(
        &self,
        session: &str,
        request: &str,
        question: Option<Question>,
        event: EventKind,
    ) -> Option<InteractionResponse> {
        let (tx, rx) = oneshot::channel();
        {
            let mut hub = self.0.lock().await;
            let turn = hub.turns.get(session)?.clone();
            if turn.sink.is_closed() || *turn.stop.borrow() {
                return None;
            }
            if hub.pending.contains_key(request) {
                return None;
            }
            hub.pending.insert(
                request.into(),
                Pending {
                    session: session.into(),
                    question,
                    reply: tx,
                },
            );
            emit(&turn.sink, session, &turn.id, event);
        }
        rx.await.ok()
    }
}
#[async_trait]
impl PermissionHandler for Handlers {
    async fn handle(
        &self,
        session: sdk::SessionId,
        request: sdk::RequestId,
        data: sdk::PermissionRequestData,
    ) -> PermissionResult {
        let session = session.to_string();
        if self.0.lock().await.decline_approvals.contains(&session) {
            return PermissionResult::reject(None);
        }
        let id = request.to_string();
        let raw = serde_json::to_value(&data).unwrap_or(Value::Null);
        let text = data
            .kind
            .as_ref()
            .and_then(|k| serde_json::to_value(k).ok())
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_else(|| "Permission required".into());
        match self
            .ask(
                &session,
                &id,
                None,
                EventKind::Approval {
                    request_id: id.clone(),
                    text,
                    detail: Some(raw.to_string()),
                },
            )
            .await
        {
            Some(InteractionResponse::Approval { decision })
                if decision == "allow" || decision == "approve" || decision == "once" =>
            {
                PermissionResult::approve_once()
            }
            _ => PermissionResult::reject(None),
        }
    }
}
#[async_trait]
impl UserInputHandler for Handlers {
    async fn handle(
        &self,
        session: sdk::SessionId,
        _request: Option<sdk::RequestId>,
        text: String,
        choices: Option<Vec<String>>,
        allow: Option<bool>,
    ) -> Option<UserInputResponse> {
        let id = format!("input_{}", uuid::Uuid::new_v4().simple());
        let question = Question {
            id: "0".into(),
            text: text.clone(),
            choices: choices
                .unwrap_or_default()
                .into_iter()
                .map(|label| Choice {
                    id: label.clone(),
                    label,
                    description: None,
                })
                .collect(),
            multiple: false,
            allow_custom: allow.unwrap_or(true),
        };
        let response = self
            .ask(
                &session.to_string(),
                &id,
                Some(question.clone()),
                EventKind::Questions {
                    request_id: id.clone(),
                    text,
                    questions: vec![question.clone()],
                },
            )
            .await?;
        match response {
            InteractionResponse::Answers { answers } => validate_answer(&question, &answers).ok(),
            _ => None,
        }
    }
}
fn validate_answer(question: &Question, answers: &[Answer]) -> Result<UserInputResponse> {
    if answers.len() != 1 || answers[0].question_id != question.id {
        return Err(AgentError::msg(
            "Exactly one matching question answer is required",
        ));
    }
    let answer = &answers[0];
    if let Some(custom) = answer.custom_text.as_ref().filter(|s| !s.trim().is_empty()) {
        if !question.allow_custom || !answer.choice_ids.is_empty() {
            return Err(AgentError::msg(
                "Custom answer is unavailable or mixed with choices",
            ));
        }
        return Ok(UserInputResponse {
            answer: custom.clone(),
            was_freeform: true,
        });
    }
    if answer.choice_ids.len() != 1
        || !question
            .choices
            .iter()
            .any(|c| c.id == answer.choice_ids[0])
    {
        return Err(AgentError::msg("Select exactly one offered option"));
    }
    Ok(UserInputResponse {
        answer: answer.choice_ids[0].clone(),
        was_freeform: false,
    })
}
pub struct CopilotConnector {
    config: ConnectorConfig,
    client: OnceCell<sdk::Client>,
    lifecycle: Mutex<()>,
    sessions: Mutex<HashMap<String, Arc<sdk::session::Session>>>,
    hub: Arc<Mutex<Hub>>,
    disposed: AtomicBool,
}
impl CopilotConnector {
    pub fn new(config: ConnectorConfig) -> Self {
        Self {
            config,
            client: OnceCell::new(),
            lifecycle: Mutex::new(()),
            sessions: Mutex::new(HashMap::new()),
            hub: Arc::new(Mutex::new(Hub::default())),
            disposed: AtomicBool::new(false),
        }
    }
    fn check(&self) -> Result<()> {
        if self.disposed.load(Ordering::SeqCst) {
            Err(AgentError::msg("Copilot connector disposed"))
        } else {
            Ok(())
        }
    }
    fn client_options(&self) -> sdk::ClientOptions {
        let process = sdk::SpawnedProcessOptions {
            program: sdk::CliProgram::Path(
                self.config
                    .executable
                    .clone()
                    .unwrap_or_else(|| PathBuf::from("copilot")),
            ),
            args: self.config.args.iter().map(Into::into).collect(),
            env: (!self.config.env.is_empty()).then(|| {
                std::env::vars_os()
                    .chain(
                        self.config
                            .env
                            .iter()
                            .map(|(key, value)| (key.into(), value.into())),
                    )
                    .collect()
            }),
            ..Default::default()
        };
        sdk::ClientOptions::new(sdk::ClientMode::CodingAgent)
            .with_runtime(sdk::RuntimeConnection::for_spawned_stdio(process))
    }
    async fn client(&self) -> Result<sdk::Client> {
        let _guard = self.lifecycle.lock().await;
        self.check()?;
        let client = self
            .client
            .get_or_try_init(|| async {
                sdk::Client::start(self.client_options())
                    .await
                    .map_err(sdk_error)
            })
            .await?;
        Ok(client.clone())
    }
    async fn session(&self, id: &str) -> Result<Arc<sdk::session::Session>> {
        self.check()?;
        self.sessions
            .lock()
            .await
            .get(id)
            .cloned()
            .ok_or_else(|| AgentError::msg("Session must be created or resumed on this connector"))
    }
    async fn settle(&self, id: &str, stop: bool) {
        let mut hub = self.hub.lock().await;
        if stop {
            if let Some(turn) = hub.turns.get(id) {
                let _ = turn.stop.send(true);
            }
        }
        hub.pending.retain(|_, p| p.session != id);
    }
}
fn configuration_catalog(value: &Value, has_auto: bool) -> Vec<ConfigurationModel> {
    let mut choices: Vec<_> = model_catalog(value, "id", "name")
        .into_iter()
        .map(|model| {
            let native = value
                .as_array()
                .into_iter()
                .flatten()
                .find(|entry| entry["id"] == model.id);
            let efforts = native
                .and_then(|entry| entry["supportedReasoningEfforts"].as_array())
                .into_iter()
                .flatten()
                .filter_map(|effort| effort.as_str().map(str::to_owned))
                .collect();
            let default_effort = native
                .and_then(|entry| entry["defaultReasoningEffort"].as_str())
                .map(str::to_owned);
            ConfigurationModel {
                id: model.id,
                label: model.label,
                efforts,
                effort_required: false,
                default_effort,
                speeds: Vec::new(),
            }
        })
        .collect();
    if has_auto && !choices.iter().any(|model| model.id == "auto") {
        choices.insert(
            0,
            ConfigurationModel {
                id: "auto".into(),
                label: "Auto".into(),
                // The Auto catalog describes routing tiers, not reasoning levels.
                // Use the standard levels accepted by the native effort setter.
                efforts: ["low", "medium", "high"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect(),
                effort_required: false,
                default_effort: None,
                speeds: Vec::new(),
            },
        );
    }
    choices
}

fn sdk_error(error: impl std::fmt::Display) -> AgentError {
    AgentError::msg(format!("Copilot SDK: {error}"))
}
#[async_trait]
impl AgentConnector for CopilotConnector {
    fn provider(&self) -> Provider {
        Provider::Copilot
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            resume: true,
            list_sessions: true,
            approvals: true,
            questions: true,
            tools: true,
            artifacts: true,
        }
    }
    fn starting_permission_default(&self) -> Option<&'static str> {
        (self.config.enable_session_permission_modes && !self.config.app_tools_only)
            .then_some("ask")
    }
    fn initial_permission_modes(&self) -> Vec<PermissionMode> {
        if self.starting_permission_default().is_none() {
            return vec![];
        }
        vec![
            PermissionMode::new("ask", "Ask on approval requests", "Copilot runs tools already permitted by its host and SDK. Frame asks before approving any request Copilot sends."),
            PermissionMode::new("declineRequests", "Decline approval requests", "Frame declines all Copilot approval requests. Existing host and SDK tool permissions still apply."),
        ]
    }
    fn fixed_permission_description(&self) -> Option<&'static str> {
        Some("Copilot uses its host and SDK tool policy. Approval requests are sent to Frame.")
    }
    async fn create_session(&self, options: SessionOptions) -> Result<SessionInfo> {
        self.create_with_starting_permission(options, None, None)
            .await
    }
    async fn create_with_starting_permission(
        &self,
        options: SessionOptions,
        effort: Option<&str>,
        permission: Option<&str>,
    ) -> Result<SessionInfo> {
        self.check()?;
        if effort.is_some()
            || permission.is_some_and(|id| {
                !self
                    .initial_permission_modes()
                    .iter()
                    .any(|mode| mode.id == id)
            })
        {
            return Err(AgentError::Unsupported(
                "Copilot starting configuration".into(),
            ));
        }
        if let Some(id) = &options.resume_id {
            if let Some(session) = self.sessions.lock().await.get(id) {
                if permission.is_some() {
                    return Err(AgentError::msg(
                        "Close the active Copilot session before changing its starting policy",
                    ));
                }
                return Ok(SessionInfo {
                    id: session.id().to_string(),
                    title: None,
                    cwd: Some(options.cwd),
                });
            }
        }
        let client = self.client().await?;
        let handlers = Arc::new(Handlers(self.hub.clone()));
        let system = options.system_prompt.as_ref().map(|s| {
            sdk::SystemMessageConfig::new()
                .with_mode("append")
                .with_content(s)
        });
        let events = sdk::SessionEventOptions::default().with_streaming(true);
        let permissions =
            sdk::SessionPermissionOptions::default().with_on_request(handlers.clone());
        let interaction =
            sdk::SessionInteractionOptions::default().with_on_user_input_request(handlers);
        let mut tools = sdk::SessionToolOptions::default();
        if self.config.app_tools_only {
            tools = tools.with_available_tools(self.config.app_mcp_tool_filter());
        }
        let mut mcp = sdk::SessionMcpOptions::default();
        if !self.config.mcp_servers.is_empty() {
            mcp = mcp.with_servers(serde_json::from_value(
                self.config.mcp_configuration(Provider::Copilot),
            )?);
        }
        let session = if let Some(id) = &options.resume_id {
            let mut config = sdk::ResumeSessionOptions::new(sdk::SessionId::new(id));
            config.events = events;
            config.permissions = permissions;
            config.interaction = interaction;
            config.tools = tools;
            config.mcp = mcp;
            config.working_directory = Some(PathBuf::from(&options.cwd));
            config.model = options.model;
            config.system_message = system;
            client.resume_session(config).await.map_err(sdk_error)?
        } else {
            let mut config = sdk::CreateSessionOptions::default();
            config.events = events;
            config.permissions = permissions;
            config.interaction = interaction;
            config.tools = tools;
            config.mcp = mcp;
            config.working_directory = Some(PathBuf::from(&options.cwd));
            config.model = options.model;
            config.system_message = system;
            client.create_session(config).await.map_err(sdk_error)?
        };
        if self.disposed.load(Ordering::SeqCst) {
            session.stop_event_loop().await;
            return Err(AgentError::msg("Copilot connector disposed"));
        }
        let info = SessionInfo {
            id: session.id().to_string(),
            title: None,
            cwd: Some(options.cwd),
        };
        if permission == Some("declineRequests") {
            self.hub
                .lock()
                .await
                .decline_approvals
                .insert(info.id.clone());
        }
        self.sessions
            .lock()
            .await
            .insert(info.id.clone(), Arc::new(session));
        Ok(info)
    }
    async fn list_models(&self, _session: &str) -> Result<Vec<AgentModel>> {
        Ok(self
            .configuration_models()
            .await?
            .into_iter()
            .map(|model| AgentModel {
                id: model.id,
                label: model.label,
            })
            .collect())
    }
    fn can_configure_turn(&self) -> bool {
        true
    }
    async fn configuration_models(&self) -> Result<Vec<ConfigurationModel>> {
        let catalogue = self
            .client()
            .await?
            .rpc()
            .models()
            .list()
            .await
            .map_err(sdk_error)?;
        // list_models() drops the Auto metadata, which can be the only available choice.
        Ok(configuration_catalog(
            &serde_json::to_value(catalogue.models)?,
            catalogue.auto.is_some(),
        ))
    }
    async fn list_sessions(&self) -> Result<Vec<SessionInfo>> {
        Ok(self
            .client()
            .await?
            .list_sessions(None)
            .await
            .map_err(sdk_error)?
            .into_iter()
            .map(|s| SessionInfo {
                id: s.session_id.to_string(),
                title: s.summary,
                cwd: None,
            })
            .collect())
    }
    async fn send(&self, id: &str, prompt: Prompt, sink: EventSink) -> Result<()> {
        self.send_configured(id, prompt, sink, TurnConfiguration::default())
            .await
    }
    async fn send_configured(
        &self,
        id: &str,
        prompt: Prompt,
        sink: EventSink,
        configuration: TurnConfiguration,
    ) -> Result<()> {
        let session = self.session(id).await?;
        let (stop, stopped) = watch::channel(false);
        {
            let mut hub = self.hub.lock().await;
            self.check()?;
            if hub.turns.contains_key(id) {
                return Err(AgentError::msg(
                    "Copilot session already has an active turn",
                ));
            }
            hub.turns.insert(
                id.into(),
                Turn {
                    id: prompt.turn_id.clone(),
                    sink: sink.clone(),
                    stop,
                },
            );
        }
        let mut subscription = session.subscribe();
        let result = async {
            while let Some(startup) = subscription.recv().now_or_never() {
                let event = startup.map_err(sdk_error)?;
                emit(
                    &sink,
                    id,
                    &prompt.turn_id,
                    EventKind::Metadata {
                        name: "copilot.bootstrap".into(),
                        data: serde_json::to_value(&event)?,
                    },
                );
            }
            if *stopped.borrow() {
                return Ok(());
            }
            if let Some(model) = configuration.model {
                let rpc = session.rpc();
                let models = rpc.model();
                let current = models.get_current().await.map_err(sdk_error)?;
                let model_changed = current.model_id.as_deref() != Some(model.as_str());
                if configuration.effort.is_none() && current.reasoning_effort.is_some() {
                    // The typed model switch omits absent values. An explicit null clears the override.
                    session.client().call("session.model.switchTo", Some(serde_json::json!({
                        "sessionId": session.id().to_string(),
                        "modelId": model,
                        "reasoningEffort": null,
                    }))).await.map_err(sdk_error)?;
                } else if model_changed {
                    session.set_model(&model, None).await.map_err(sdk_error)?;
                }
                if let Some(effort) = configuration.effort {
                    // A model switch can reset Auto's effort. Apply the level after switching.
                    if model_changed || current.reasoning_effort.as_deref() != Some(effort.as_str()) {
                        let confirmed = models.set_reasoning_effort(sdk::rpc::ModelSetReasoningEffortRequest {
                            reasoning_effort: effort.clone(),
                        }).await.map_err(sdk_error)?;
                        if confirmed.reasoning_effort != effort {
                            return Err(AgentError::msg("Copilot did not confirm the requested effort"));
                        }
                    }
                }
            }
            if *stopped.borrow() {
                return Ok(());
            }
            let mut message = sdk::MessageOptions::new(prompt.text.clone())
                .with_wait_timeout(std::time::Duration::from_secs(3600));
            if !prompt.images.is_empty() {
                let attachments = prompt
                    .parts(Provider::Copilot)
                    .into_iter()
                    .skip(1)
                    .map(serde_json::from_value)
                    .collect::<std::result::Result<Vec<sdk::Attachment>, _>>()?;
                message = message.with_attachments(attachments);
            }
            // A session-wide idle event can be left over from a cancelled request.
            // Use the SDK's request-correlated terminal while still streaming events.
            let completion = session.send_and_wait(message);
            tokio::pin!(completion);
            let mut mapping = Mapping::default();
            let mut forward = |event: sdk::SessionEvent| -> Result<()> {
                if *stopped.borrow() {
                    return Ok(());
                }
                if !matches!(event.event_type.as_str(), "session.idle" | "session.error") {
                    for mapped in mapping.event(&event.event_type, &event.data, &event.id) {
                        emit(&sink, id, &prompt.turn_id, mapped);
                    }
                }
                emit(
                    &sink,
                    id,
                    &prompt.turn_id,
                    EventKind::Metadata {
                        name: "copilot.event".into(),
                        data: serde_json::to_value(&event)?,
                    },
                );
                Ok(())
            };
            let mut abort_reasserted = false;
            let terminal = loop {
                tokio::select! { biased;
                    result = &mut completion => break result,
                    event = subscription.recv() => {
                        let event = event.map_err(sdk_error)?;
                        // Stop can reach the SDK before it has enqueued this request.
                        // Reassert it once the stopped request starts, before allowing reuse.
                        if *stopped.borrow() && !abort_reasserted && event.event_type == "user.message" {
                            abort_reasserted = true;
                            // Keep waiting for correlated completion even if abort fails.
                            let _ = session.abort().await;
                        }
                        forward(event)?;
                    },
                }
            };
            while let Some(event) = subscription.recv().now_or_never() {
                forward(event.map_err(sdk_error)?)?;
            }
            if !*stopped.borrow() {
                terminal.map_err(sdk_error)?;
                for mapped in mapping.event("session.idle", &Value::Null, "") {
                    emit(&sink, id, &prompt.turn_id, mapped);
                }
            }
            Ok(())
        }
        .await;
        if *stopped.borrow() {
            emit(
                &sink,
                id,
                &prompt.turn_id,
                EventKind::Completed {
                    status: "cancelled".into(),
                    error: None,
                },
            );
        }
        self.settle(id, false).await;
        self.hub.lock().await.turns.remove(id);
        result
    }
    async fn respond(&self, id: &str, request: &str, response: InteractionResponse) -> Result<()> {
        self.check()?;
        let mut hub = self.hub.lock().await;
        let pending = hub
            .pending
            .get(request)
            .filter(|p| p.session == id)
            .ok_or_else(|| AgentError::msg("Unknown pending interaction"))?;
        match (&pending.question, &response) {
            (None, InteractionResponse::Approval { decision })
                if ["allow", "approve", "once", "reject", "deny"].contains(&decision.as_str()) => {}
            (Some(question), InteractionResponse::Answers { answers }) => {
                validate_answer(question, answers)?;
            }
            (_, InteractionResponse::Cancel) => {}
            _ => {
                return Err(AgentError::msg(
                    "Invalid response for pending Copilot interaction",
                ))
            }
        }
        hub.pending
            .remove(request)
            .unwrap()
            .reply
            .send(response)
            .map_err(|_| AgentError::msg("Interaction is no longer pending"))
    }
    async fn cancel(&self, id: &str) -> Result<()> {
        let session = self.session(id).await?;
        self.settle(id, true).await;
        session.abort().await.map_err(sdk_error)
    }
    async fn close_session(&self, session: &str) -> Result<()> {
        self.hub.lock().await.decline_approvals.remove(session);
        let session = self.sessions.lock().await.remove(session);
        if let Some(session) = session {
            session.disconnect().await.map_err(sdk_error)?;
        }
        Ok(())
    }
    async fn dispose(&self) -> Result<()> {
        let _guard = self.lifecycle.lock().await;
        if self.disposed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        {
            let mut hub = self.hub.lock().await;
            for turn in hub.turns.values() {
                let _ = turn.stop.send(true);
            }
            hub.pending.clear();
        }
        let sessions: Vec<_> = self.sessions.lock().await.drain().map(|(_, s)| s).collect();
        for session in sessions {
            session.stop_event_loop().await;
        }
        if let Some(client) = self.client.get() {
            client.stop().await.map_err(sdk_error)?;
        }
        Ok(())
    }
}
#[derive(Default)]
struct Mapping {
    phases: HashMap<String, String>,
    messages: HashMap<String, String>,
    last_message: Option<String>,
    tools: HashMap<String, String>,
    outputs: HashMap<String, String>,
}
impl Mapping {
    fn event(&mut self, kind: &str, data: &Value, event_id: &str) -> Vec<EventKind> {
        let s = |key: &str| data[key].as_str().unwrap_or("").to_string();
        let mut out = vec![];
        match kind {
            "assistant.message_start" => {
                self.phases.insert(s("messageId"), s("phase"));
            }
            "assistant.message_delta" => {
                let id = s("messageId");
                let text = s("deltaContent");
                self.messages.entry(id.clone()).or_default().push_str(&text);
                self.last_message = Some(id.clone());
                out.push(EventKind::Message {
                    id: id.clone(),
                    text,
                    phase: phase(self.phases.get(&id).map(String::as_str)),
                    delta: true,
                });
            }
            "assistant.message" => {
                let id = s("messageId");
                let p = data["phase"].as_str();
                let intermediate = data["toolRequests"]
                    .as_array()
                    .is_some_and(|v| !v.is_empty());
                let message_phase = if p.is_none() && intermediate {
                    "intermediate".into()
                } else {
                    phase(p)
                };
                self.phases.insert(
                    id.clone(),
                    if p.is_none() && !intermediate {
                        String::new()
                    } else {
                        message_phase.clone()
                    },
                );
                self.messages.insert(id.clone(), s("content"));
                self.last_message = Some(id.clone());
                out.push(EventKind::Message {
                    id,
                    text: s("content"),
                    phase: message_phase,
                    delta: false,
                });
            }
            "assistant.reasoning_delta" | "assistant.reasoning" => out.push(EventKind::Thinking {
                id: s("reasoningId"),
                text: if kind.ends_with("delta") {
                    s("deltaContent")
                } else {
                    s("content")
                },
                delta: kind.ends_with("delta"),
                finished: !kind.ends_with("delta"),
            }),
            "tool.shell_output" => {
                let id = s("toolCallId");
                let output = self.outputs.entry(id.clone()).or_default();
                output.push_str(&s("text"));
                out.push(EventKind::Activity {
                    id: id.clone(),
                    label: self
                        .tools
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| "Tool".into()),
                    text: String::new(),
                    output: output.clone(),
                    status: "running".into(),
                });
            }
            "tool.execution_start" => {
                let id = s("toolCallId");
                let label = s("toolName");
                self.tools.insert(id.clone(), label.clone());
                out.push(EventKind::Activity {
                    id,
                    label,
                    text: data["arguments"].to_string(),
                    output: String::new(),
                    status: "running".into(),
                });
            }
            "tool.execution_progress"
            | "tool.execution_partial_result"
            | "tool.execution_complete" => {
                let id = s("toolCallId");
                let complete = kind == "tool.execution_complete";
                out.push(EventKind::Activity {
                    id: id.clone(),
                    label: self
                        .tools
                        .get(&id)
                        .cloned()
                        .unwrap_or_else(|| "Tool".into()),
                    text: s("progressMessage"),
                    output: if complete {
                        data["result"]["content"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| data["result"].to_string())
                    } else {
                        s("partialOutput")
                    },
                    status: if complete {
                        if data["success"] == false {
                            "failed"
                        } else {
                            "completed"
                        }
                    } else {
                        "running"
                    }
                    .into(),
                });
                if complete {
                    for edit in data["fileEdits"].as_array().unwrap_or(&vec![]) {
                        if let Some(path) = edit["path"].as_str() {
                            out.push(EventKind::Artifact {
                                id: format!("{id}:{path}"),
                                name: PathBuf::from(path)
                                    .file_name()
                                    .unwrap_or_default()
                                    .to_string_lossy()
                                    .into(),
                                url: None,
                                path: Some(path.into()),
                                mime_type: None,
                            });
                        }
                    }
                }
            }
            "session.idle" => {
                if let Some(id) = &self.last_message {
                    let known = self.phases.get(id).map(String::as_str);
                    if data["aborted"] != true
                        && !matches!(known, Some("intermediate") | Some("commentary"))
                    {
                        out.push(EventKind::Message {
                            id: id.clone(),
                            text: self.messages.get(id).cloned().unwrap_or_default(),
                            phase: "final".into(),
                            delta: false,
                        });
                    }
                }
                out.push(EventKind::Completed {
                    status: if data["aborted"] == true {
                        "cancelled"
                    } else {
                        "completed"
                    }
                    .into(),
                    error: None,
                });
            }
            "session.error" => out.push(EventKind::Completed {
                status: "failed".into(),
                error: Some(
                    data["message"]
                        .as_str()
                        .map(str::to_owned)
                        .unwrap_or_else(|| data.to_string()),
                ),
            }),
            "session.info" => out.push(EventKind::Status {
                message: data["message"].as_str().unwrap_or(event_id).into(),
            }),
            _ => {}
        }
        out
    }
}
fn phase(value: Option<&str>) -> String {
    match value {
        Some("final_answer") | Some("final") | Some("response") | Some("answer") => "final".into(),
        Some("commentary") | Some("thinking") | Some("intermediate") => "intermediate".into(),
        Some(_) => "intermediate".into(),
        _ => "intermediate".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn question() -> Question {
        Question {
            id: "0".into(),
            text: "Pick".into(),
            choices: vec![Choice {
                id: "A".into(),
                label: "A".into(),
                description: None,
            }],
            multiple: false,
            allow_custom: false,
        }
    }
    #[test]
    fn rejects_unknown_and_custom_answers() {
        let q = question();
        assert!(validate_answer(
            &q,
            &[Answer {
                question_id: "0".into(),
                choice_ids: vec!["B".into()],
                custom_text: None
            }]
        )
        .is_err());
        assert!(validate_answer(
            &q,
            &[Answer {
                question_id: "0".into(),
                choice_ids: vec![],
                custom_text: Some("custom".into())
            }]
        )
        .is_err());
    }
    #[test]
    fn preserves_intermediate_and_final_phases() {
        let mut m = Mapping::default();
        let result = m.event(
            "assistant.message",
            &json!({"messageId":"m","content":"plan","phase":"commentary"}),
            "e",
        );
        assert!(matches!(&result[0],EventKind::Message{phase,..}if phase=="intermediate"));
        let done = m.event("session.idle", &json!({}), "e");
        assert_eq!(done.len(), 1);
        let result = m.event(
            "assistant.message",
            &json!({"messageId":"f","content":"answer","phase":"final_answer"}),
            "e",
        );
        assert!(matches!(&result[0],EventKind::Message{phase,..}if phase=="final"));
    }
    #[tokio::test]
    async fn construction_and_disposal_never_start_client() {
        let c = CopilotConnector::new(Default::default());
        assert!(c.client.get().is_none());
        c.dispose().await.unwrap();
        assert!(c.client.get().is_none());
        assert!(c.list_sessions().await.is_err());
    }
    #[tokio::test]
    async fn permission_handler_waits_and_rejects_when_cancelled() {
        let c = CopilotConnector::new(Default::default());
        let (sink, mut events) = tokio::sync::mpsc::unbounded_channel();
        let (stop, _) = watch::channel(false);
        c.hub.lock().await.turns.insert(
            "s".into(),
            Turn {
                id: "t".into(),
                sink,
                stop,
            },
        );
        let handlers = Handlers(c.hub.clone());
        let task = tokio::spawn(async move {
            PermissionHandler::handle(
                &handlers,
                sdk::SessionId::new("s"),
                sdk::RequestId::new("r"),
                Default::default(),
            )
            .await
        });
        assert!(matches!(
            events.recv().await.unwrap().event,
            EventKind::Approval { .. }
        ));
        assert!(!task.is_finished());
        c.settle("s", true).await;
        let result = task.await.unwrap();
        assert!(format!("{result:?}").contains("Reject"));
    }
    #[tokio::test]
    async fn host_answers_callback_without_observer_subscription() {
        let c = CopilotConnector::new(Default::default());
        let (sink, mut events) = tokio::sync::mpsc::unbounded_channel();
        let (stop, _) = watch::channel(false);
        c.hub.lock().await.turns.insert(
            "s".into(),
            Turn {
                id: "t".into(),
                sink,
                stop,
            },
        );
        let handlers = Handlers(c.hub.clone());
        let task = tokio::spawn(async move {
            UserInputHandler::handle(
                &handlers,
                sdk::SessionId::new("s"),
                None,
                "Pick".into(),
                Some(vec!["A".into()]),
                Some(false),
            )
            .await
        });
        let request = match events.recv().await.unwrap().event {
            EventKind::Questions { request_id, .. } => request_id,
            _ => panic!(),
        };
        c.respond(
            "s",
            &request,
            InteractionResponse::Answers {
                answers: vec![Answer {
                    question_id: "0".into(),
                    choice_ids: vec!["A".into()],
                    custom_text: None,
                }],
            },
        )
        .await
        .unwrap();
        let answer = task.await.unwrap().unwrap();
        assert_eq!(answer.answer, "A");
        assert!(!answer.was_freeform);
    }
}

#[cfg(test)]
mod stream_tests {
    use super::*;
    #[test]
    fn unphased_text_is_promoted_only_at_successful_idle() {
        let mut mapping = Mapping::default();
        let provisional = mapping.event(
            "assistant.message",
            &json!({"messageId":"m","content":"Answer"}),
            "e",
        );
        assert!(matches!(&provisional[0],EventKind::Message{phase,..}if phase=="intermediate"));
        let completed = mapping.event("session.idle", &json!({}), "e");
        assert!(
            matches!(&completed[0],EventKind::Message{text,phase,delta:false,..}if text=="Answer" && phase=="final")
        );
        let cancelled = mapping.event("session.idle", &json!({"aborted":true}), "e");
        assert_eq!(cancelled.len(), 1);
        assert!(matches!(&cancelled[0],EventKind::Completed{status,..}if status=="cancelled"));
    }
    #[test]
    fn shell_chunks_accumulate_and_file_edits_remain_paths() {
        let mut mapping = Mapping::default();
        mapping.event(
            "tool.shell_output",
            &json!({"toolCallId":"tool","text":"a"}),
            "e",
        );
        let second = mapping.event(
            "tool.shell_output",
            &json!({"toolCallId":"tool","text":"b"}),
            "e",
        );
        assert!(matches!(&second[0],EventKind::Activity{output,..}if output=="ab"));
        let complete=mapping.event("tool.execution_complete",&json!({"toolCallId":"tool","success":true,"fileEdits":[{"kind":"update","path":"/work/result.txt"}]}),"e");
        assert!(
            matches!(&complete[1],EventKind::Artifact{url:None,path:Some(path),..}if path=="/work/result.txt")
        );
    }
    #[tokio::test]
    async fn host_permission_decision_resolves_exact_request() {
        let connector = CopilotConnector::new(Default::default());
        let (sink, mut events) = tokio::sync::mpsc::unbounded_channel();
        let (stop, _) = watch::channel(false);
        connector.hub.lock().await.turns.insert(
            "s".into(),
            Turn {
                id: "t".into(),
                sink,
                stop,
            },
        );
        let handlers = Handlers(connector.hub.clone());
        let pending = tokio::spawn(async move {
            PermissionHandler::handle(
                &handlers,
                sdk::SessionId::new("s"),
                sdk::RequestId::new("r"),
                Default::default(),
            )
            .await
        });
        events.recv().await.unwrap();
        assert!(connector
            .respond(
                "other",
                "r",
                InteractionResponse::Approval {
                    decision: "once".into()
                }
            )
            .await
            .is_err());
        connector
            .respond(
                "s",
                "r",
                InteractionResponse::Approval {
                    decision: "once".into(),
                },
            )
            .await
            .unwrap();
        assert!(format!("{:?}", pending.await.unwrap()).contains("ApproveOnce"));
        assert!(connector.hub.lock().await.pending.is_empty());
    }
}

#[cfg(test)]
mod canonical_wire_tests {
    use super::*;
    #[tokio::test]
    async fn chat_allow_and_deny_resolve_real_sdk_permission_handler() {
        for (decision, expected) in [("allow", "ApproveOnce"), ("deny", "Reject")] {
            let connector = CopilotConnector::new(Default::default());
            let (sink, mut events) = tokio::sync::mpsc::unbounded_channel();
            let (stop, _) = watch::channel(false);
            connector.hub.lock().await.turns.insert(
                "s".into(),
                Turn {
                    id: "t".into(),
                    sink,
                    stop,
                },
            );
            let handlers = Handlers(connector.hub.clone());
            let pending = tokio::spawn(async move {
                PermissionHandler::handle(
                    &handlers,
                    sdk::SessionId::new("s"),
                    sdk::RequestId::new("r"),
                    Default::default(),
                )
                .await
            });
            events.recv().await.unwrap();
            connector
                .respond(
                    "s",
                    "r",
                    InteractionResponse::Approval {
                        decision: decision.into(),
                    },
                )
                .await
                .unwrap();
            assert!(format!("{:?}", pending.await.unwrap()).contains(expected));
        }
    }
    #[test]
    fn provider_phases_always_normalize_to_public_contract() {
        for (provider, expected) in [
            ("answer", "final"),
            ("final_answer", "final"),
            ("response", "final"),
            ("final", "final"),
            ("commentary", "intermediate"),
            ("future_phase", "intermediate"),
        ] {
            assert_eq!(phase(Some(provider)), expected);
            let mut mapping = Mapping::default();
            let events = mapping.event(
                "assistant.message",
                &json!({"messageId":"m","content":"Text","phase":provider}),
                "e",
            );
            assert!(matches!(&events[0],EventKind::Message{phase,..}if phase==expected));
        }
    }
}

#[cfg(test)]
#[test]
fn copilot_catalog_shows_auto_when_the_runtime_advertises_it_separately() {
    let choices = configuration_catalog(&json!([]), true);
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].id, "auto");
    assert_eq!(choices[0].efforts, ["low", "medium", "high"]);
    assert!(configuration_catalog(&json!([]), false).is_empty());

    let actual = json!([{"id":"auto","name":"Auto","supportedReasoningEfforts":["high"]}]);
    let choices = configuration_catalog(&actual, true);
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].efforts, ["high"]);
}
