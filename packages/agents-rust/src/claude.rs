use crate::{rpc::RpcClient, types::*};
use async_trait::async_trait;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use tokio::sync::{Mutex, OnceCell};

struct PermissionState {
    advertised: SessionPermissions,
    confirmed: bool,
}

pub struct ClaudeConnector {
    config: ConnectorConfig,
    rpc: OnceCell<Arc<RpcClient>>,
    permissions: Mutex<HashMap<String, Arc<Mutex<PermissionState>>>>,
    disposed: AtomicBool,
}
impl ClaudeConnector {
    pub fn new(config: ConnectorConfig) -> Self {
        Self {
            config,
            rpc: OnceCell::new(),
            permissions: Mutex::new(HashMap::new()),
            disposed: AtomicBool::new(false),
        }
    }
    async fn connection(&self) -> Result<&Arc<RpcClient>> {
        if self.disposed.load(Ordering::Acquire) {
            return Err(AgentError::msg("Claude connector disposed"));
        }
        self.rpc
            .get_or_try_init(|| async {
                let mut config = self.config.clone();
                config.executable = Some(
                    config
                        .python
                        .clone()
                        .or(config.executable.clone())
                        .unwrap_or_else(|| "python".into()),
                );
                let helper = config.helper.clone().unwrap_or_else(|| {
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("python/frame_claude_agent.py")
                });
                if config.args.is_empty() {
                    config.args = vec!["-u".into(), helper.to_string_lossy().into_owned()];
                }
                let rpc = RpcClient::spawn(&config, "python", &[]).await?;
                if let Err(error) = rpc.request("initialize", json!({})).await {
                    let _ = rpc.shutdown().await;
                    return Err(error);
                }
                Ok(rpc)
            })
            .await
    }
}
#[async_trait]
impl AgentConnector for ClaudeConnector {
    fn provider(&self) -> Provider {
        Provider::Claude
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            resume: true,
            list_sessions: true,
            approvals: true,
            questions: true,
            tools: true,
            artifacts: false,
        }
    }
    async fn create_session(&self, options: SessionOptions) -> Result<SessionInfo> {
        self.create_configured_session(options, None).await
    }
    fn can_configure_session_effort(&self) -> bool {
        true
    }
    async fn create_configured_session(
        &self,
        options: SessionOptions,
        effort: Option<&str>,
    ) -> Result<SessionInfo> {
        let mut params = serde_json::to_value(options)?;
        if let Some(effort) = effort {
            params["effort"] = json!(effort);
        }
        params["appToolsOnly"] = json!(self.config.app_tools_only);
        if self.config.enable_session_permission_modes && !self.config.app_tools_only {
            params["enablePermissionModes"] = json!(true);
        }
        if !self.config.mcp_servers.is_empty() {
            params["mcpServers"] = self.config.mcp_configuration(Provider::Claude);
        }
        let value = self
            .connection()
            .await?
            .request("session/create", params)
            .await?;
        let info: SessionInfo = serde_json::from_value(value.clone())?;
        if let (true, false, Ok(permissions)) = (
            self.config.enable_session_permission_modes,
            self.config.app_tools_only,
            serde_json::from_value::<SessionPermissions>(value["permissions"].clone()),
        ) {
            self.permissions.lock().await.insert(
                info.id.clone(),
                Arc::new(Mutex::new(PermissionState {
                    advertised: permissions,
                    confirmed: true,
                })),
            );
        }
        Ok(info)
    }
    fn initial_permission_modes(&self) -> Vec<PermissionMode> {
        if !self.config.enable_session_permission_modes || self.config.app_tools_only {
            return Vec::new();
        }
        [("default", "Default"), ("acceptEdits", "Accept edits")]
            .into_iter()
            .map(|(id, label)| PermissionMode {
                id: id.into(),
                label: label.into(),
                description: None,
            })
            .collect()
    }
    async fn permission_modes(&self, session: &str) -> Option<SessionPermissions> {
        let permissions = self.permissions.lock().await.get(session).cloned()?;
        let state = permissions.lock().await;
        state.confirmed.then(|| state.advertised.clone())
    }
    async fn set_permission_mode(&self, session: &str, mode: &str) -> Result<String> {
        let allowed = self
            .permissions
            .lock()
            .await
            .get(session)
            .cloned()
            .ok_or_else(|| AgentError::Unsupported("Claude session permission modes".into()))?;
        let mut state = allowed.lock().await;
        if !state
            .advertised
            .modes
            .iter()
            .any(|choice| choice.id == mode)
        {
            return Err(AgentError::msg(
                "Permission mode is not available for this Claude session",
            ));
        }
        // A lost acknowledgement cannot tell us whether the provider changed modes.
        state.confirmed = false;
        let value = self
            .connection()
            .await?
            .request(
                "session/setPermissionMode",
                json!({"sessionId":session,"mode":mode}),
            )
            .await?;
        if value["activeMode"] != mode {
            return Err(AgentError::msg(
                "Claude helper did not confirm a permission mode",
            ));
        }
        state.advertised.active_mode = mode.into();
        state.confirmed = true;
        Ok(mode.into())
    }
    async fn list_sessions(&self) -> Result<Vec<SessionInfo>> {
        Ok(serde_json::from_value(
            self.connection()
                .await?
                .request("session/list", json!({}))
                .await?,
        )?)
    }
    async fn list_models(&self, session: &str) -> Result<Vec<AgentModel>> {
        let rpc = self
            .rpc
            .get()
            .ok_or_else(|| AgentError::msg("Claude is not connected"))?;
        let result = rpc
            .request("models/list", json!({"sessionId":session}))
            .await?;
        Ok(model_catalog(&result, "value", "displayName"))
    }
    async fn send(&self, session: &str, prompt: Prompt, sink: EventSink) -> Result<()> {
        let policy = self.permissions.lock().await.get(session).cloned();
        if let Some(policy) = policy {
            if !policy.lock().await.confirmed {
                return Err(AgentError::msg(
                    "Claude permission mode is unconfirmed; start a new session",
                ));
            }
        }
        let rpc = self.connection().await?;
        let mut events = rpc.subscribe();
        let request = rpc.request_long("turn/send", {
            let mut params =
                json!({"sessionId":session,"turnId":prompt.turn_id,"text":prompt.text});
            if !prompt.images.is_empty() {
                params["content"] = json!(prompt.parts(Provider::Claude));
            }
            params
        });
        tokio::pin!(request);
        loop {
            tokio::select! {biased;
                event=events.recv()=>{
                    let value=event.map_err(|e|AgentError::msg(format!("Claude helper event stream failed: {e}")))?;
                    if value["method"]=="transport/closed" {return Err(AgentError::msg("Claude helper disconnected"));}
                    if value["method"]!="event" {continue;}
                    let event:AgentEvent=serde_json::from_value(value["params"].clone())?;
                    if event.session_id!=session||event.turn_id!=prompt.turn_id {continue;}
                    let done=matches!(event.event,EventKind::Completed{..});let _=sink.send(event);
                    if done {let _=request.await?;return Ok(());}
                },
                result=&mut request=>{result?;return Ok(());}
            }
        }
    }
    async fn respond(
        &self,
        session: &str,
        request_id: &str,
        response: InteractionResponse,
    ) -> Result<()> {
        self.connection()
            .await?
            .request(
                "interaction/respond",
                json!({"sessionId":session,"requestId":request_id,"response":response}),
            )
            .await?;
        Ok(())
    }
    async fn cancel(&self, session: &str) -> Result<()> {
        if let Some(rpc) = self.rpc.get() {
            rpc.request("turn/cancel", json!({"sessionId":session}))
                .await?;
        }
        Ok(())
    }
    async fn close_session(&self, session: &str) -> Result<()> {
        self.permissions.lock().await.remove(session);
        if let Some(rpc) = self.rpc.get() {
            rpc.request("session/close", json!({"sessionId":session}))
                .await?;
        }
        Ok(())
    }
    async fn dispose(&self) -> Result<()> {
        self.disposed.store(true, Ordering::Release);
        if let Some(rpc) = self.rpc.get() {
            let _ = tokio::time::timeout(
                std::time::Duration::from_millis(500),
                rpc.request("shutdown", Value::Null),
            )
            .await;
            rpc.shutdown().await?;
        }
        Ok(())
    }
}
