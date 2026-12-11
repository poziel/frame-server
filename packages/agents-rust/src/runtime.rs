use crate::{
    claude::ClaudeConnector, codex::CodexConnector, gemini::GeminiConnector,
    opencode::OpenCodeConnector, types::*,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio::sync::{mpsc, watch, Mutex};

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeConfig {
    #[serde(default)]
    pub connectors: HashMap<Provider, ConnectorConfig>,
    pub application_id: Option<String>,
    pub history_path: Option<PathBuf>,
    #[serde(default)]
    pub allow_all_history: bool,
    /// Allows a trusted host to mirror archive, restore and delete into Codex's history.
    #[serde(default)]
    pub allow_desktop_history_sync: bool,
    #[serde(default)]
    pub allowed_roots: Vec<PathBuf>,
    /// When configured, only listed providers are enabled for this host.
    pub agent_configuration: Option<HashMap<Provider, ProviderConfiguration>>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnedSession {
    pub provider: Provider,
    pub provider_session_id: String,
    pub application_id: String,
    pub title: Option<String>,
    pub cwd: Option<String>,
}
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionHandle {
    pub session_id: String,
    pub provider_session_id: String,
    pub provider: Provider,
    pub capabilities: Capabilities,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
}
struct Active {
    turn: String,
    cancel: watch::Sender<bool>,
}
#[derive(Default)]
struct SessionConfiguration<'a> {
    permission: Option<&'a str>,
    effort: Option<&'a str>,
    ephemeral: bool,
    fork: Option<(&'a str, &'a str)>,
}

struct Live {
    handle: SessionHandle,
    application_id: String,
    cwd: PathBuf,
    ephemeral: bool,
    active: Mutex<Option<Active>>,
    closing: AtomicBool,
    model: Option<String>,
    starting_permission: Option<String>,
}

pub struct AgentRuntime {
    config: RuntimeConfig,
    connectors: HashMap<Provider, Arc<dyn AgentConnector>>,
    live: Mutex<HashMap<String, Arc<Live>>>,
    history: Mutex<Vec<OwnedSession>>,
    disposed: AtomicBool,
}
impl AgentRuntime {
    /// Loads only the host's ownership registry. Does not start providers or authenticate.
    pub async fn new(config: RuntimeConfig) -> Result<Self> {
        let get = |provider| {
            config
                .connectors
                .get(&provider)
                .cloned()
                .unwrap_or_default()
        };
        let mut connectors: HashMap<Provider, Arc<dyn AgentConnector>> = HashMap::new();
        connectors.insert(
            Provider::Codex,
            Arc::new(CodexConnector::new(get(Provider::Codex))),
        );
        connectors.insert(
            Provider::Claude,
            Arc::new(ClaudeConnector::new(get(Provider::Claude))),
        );
        connectors.insert(
            Provider::Gemini,
            Arc::new(GeminiConnector::new(get(Provider::Gemini))),
        );
        connectors.insert(
            Provider::Opencode,
            Arc::new(OpenCodeConnector::new(get(Provider::Opencode))),
        );
        connectors.insert(
            Provider::Copilot,
            Arc::new(crate::copilot::CopilotConnector::new(get(
                Provider::Copilot,
            ))),
        );
        Self::with_connectors(config, connectors).await
    }
    pub async fn with_connectors(
        config: RuntimeConfig,
        connectors: HashMap<Provider, Arc<dyn AgentConnector>>,
    ) -> Result<Self> {
        let history = if let Some(path) = &config.history_path {
            match tokio::fs::read(path).await {
                Ok(data) => serde_json::from_slice(&data)?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(error.into()),
            }
        } else {
            Vec::new()
        };
        Ok(Self {
            config,
            connectors,
            live: Mutex::new(HashMap::new()),
            history: Mutex::new(history),
            disposed: AtomicBool::new(false),
        })
    }
    fn check(&self) -> Result<()> {
        if self.disposed.load(Ordering::Acquire) {
            Err(AgentError::msg("Agent runtime disposed"))
        } else {
            Ok(())
        }
    }
    fn connector(&self, provider: Provider) -> Result<&Arc<dyn AgentConnector>> {
        self.provider_policy(provider)?;
        self.check()?;
        self.connectors
            .get(&provider)
            .ok_or_else(|| AgentError::Unsupported(format!("Provider {provider}")))
    }
    fn application(&self, id: &str) -> Result<String> {
        if id.trim().is_empty() {
            return Err(AgentError::msg("An application ID is required"));
        }
        if self
            .config
            .application_id
            .as_deref()
            .is_some_and(|expected| expected != id)
        {
            return Err(AgentError::msg(
                "Application ID is not authorized for this runtime",
            ));
        }
        Ok(id.into())
    }
    fn provider_policy(&self, provider: Provider) -> Result<Option<&ProviderConfiguration>> {
        self.config
            .agent_configuration
            .as_ref()
            .map(|policies| {
                policies
                    .get(&provider)
                    .ok_or_else(|| AgentError::msg("Provider is disabled by the host"))
            })
            .transpose()
    }
    fn validate_model(&self, provider: Provider, model: Option<&str>) -> Result<()> {
        if let Some(models) = self
            .provider_policy(provider)?
            .and_then(|policy| policy.models.as_ref())
        {
            if !models.iter().any(|entry| Some(entry.id.as_str()) == model) {
                return Err(AgentError::msg("Choose a model approved by the host"));
            }
        }
        Ok(())
    }
    fn validate_effort(
        &self,
        provider: Provider,
        model: Option<&str>,
        effort: Option<&str>,
        supported: bool,
    ) -> Result<()> {
        if effort.is_some() && (!supported || model.is_none()) {
            return Err(AgentError::Unsupported(
                "effort for the selected model and operation".into(),
            ));
        }
        let configured = self
            .provider_policy(provider)?
            .and_then(|policy| policy.models.as_ref());
        if let Some(entry) = configured
            .and_then(|models| models.iter().find(|entry| Some(entry.id.as_str()) == model))
        {
            if effort.is_some_and(|choice| !entry.efforts.iter().any(|value| value == choice))
                || (supported
                    && (entry.effort_required || !entry.efforts.is_empty())
                    && effort.is_none())
            {
                return Err(AgentError::msg(
                    "Choose an effort level approved for this model",
                ));
            }
        }
        Ok(())
    }
    fn validate_permission(&self, provider: Provider, mode: &str) -> Result<()> {
        if self
            .provider_policy(provider)?
            .and_then(|policy| policy.permission_modes.as_ref())
            .is_some_and(|modes| !modes.iter().any(|value| value == mode))
        {
            return Err(AgentError::msg("Permission mode is disabled by the host"));
        }
        Ok(())
    }
    async fn configuration(&self, application_id: &str, workspace: Option<&str>) -> Result<Value> {
        self.check()?;
        self.application(application_id)?;
        let Some(configured) = &self.config.agent_configuration else {
            return Err(AgentError::Unsupported(
                "agent configuration catalog".into(),
            ));
        };
        let workspace = match workspace {
            Some(cwd) => {
                self.validate_workspace(cwd).await?;
                Some(cwd)
            }
            None => None,
        };
        let mut providers = Vec::new();
        for (provider, policy) in configured {
            let connector = self.connector(*provider)?;
            let mut models = match &policy.models {
                Some(models) => models.clone(),
                None => match workspace {
                    Some(cwd) => connector
                        .configuration_models_in_workspace(cwd)
                        .await
                        .unwrap_or_default(),
                    None => connector.configuration_models().await.unwrap_or_default(),
                },
            };
            let can_configure_speed = connector.can_configure_speed();
            let discovered_speeds = if can_configure_speed
                && policy.models.is_some()
                && models.iter().any(|model| !model.speeds.is_empty())
            {
                connector.configuration_models().await.unwrap_or_default()
            } else {
                Vec::new()
            };
            let next_turn = connector.can_configure_turn();
            let session_effort = connector.can_configure_session_effort();
            for model in &mut models {
                if !can_configure_speed {
                    model.speeds.clear();
                } else if policy.models.is_some() {
                    let approved = std::mem::take(&mut model.speeds);
                    if let Some(native) =
                        discovered_speeds.iter().find(|entry| entry.id == model.id)
                    {
                        model.speeds = native
                            .speeds
                            .iter()
                            .filter(|speed| {
                                speed.id == "default"
                                    || approved.iter().any(|item| item.id == speed.id)
                            })
                            .cloned()
                            .collect();
                        if !model.speeds.iter().any(|speed| speed.accelerated) {
                            model.speeds.clear();
                        }
                    }
                }
                if next_turn || session_effort {
                    model.effort_required |= policy.models.is_some() && !model.efforts.is_empty();
                } else {
                    model.efforts.clear();
                    model.effort_required = false;
                    model.default_effort = None;
                }
            }
            let mut permissions = connector.initial_permission_modes();
            permissions.retain(|mode| self.validate_permission(*provider, &mode.id).is_ok());
            let default_model = match workspace {
                Some(cwd) if policy.models.is_none() => connector.default_model(cwd).await,
                _ => None,
            };
            providers.push(json!({"id":provider,"models":models,"modelRequired":policy.models.is_some(),
                "defaultModel":default_model,"fileUploads":true,
                "ephemeralSessions":connector.supports_ephemeral_sessions(),
                "modelChange":if next_turn {"nextTurn"} else {"newSession"},
                "effortChange":if next_turn {"nextTurn"} else if session_effort {"newSession"} else {"none"},
                "permissions":permissions,
                "permissionChange":if connector.starting_permission_default().is_some() {"newSession"} else {"idle"},
                "defaultPermission":connector.starting_permission_default().filter(|mode| self.validate_permission(*provider, mode).is_ok()).or_else(|| {
                    connector.starting_permission_default()?;
                    permissions.first().map(|mode| mode.id.as_str())
                }),
                "permissionDescription":connector.fixed_permission_description()}));
        }
        providers.sort_by(|left, right| left["id"].as_str().cmp(&right["id"].as_str()));
        Ok(json!(providers))
    }
    pub fn capabilities(&self) -> Value {
        json!(self.connectors.iter().filter(|(provider,_)|self.provider_policy(**provider).is_ok()).map(|(provider,connector)|json!({"provider":provider,"capabilities":connector.capabilities()})).collect::<Vec<_>>())
    }
    pub async fn create_session(
        &self,
        provider: Provider,
        application_id: &str,
        options: SessionOptions,
    ) -> Result<SessionHandle> {
        self.create_session_with_configuration(
            provider,
            application_id,
            options,
            SessionConfiguration::default(),
        )
        .await
    }
    async fn create_session_with_configuration(
        &self,
        provider: Provider,
        application_id: &str,
        options: SessionOptions,
        configuration: SessionConfiguration<'_>,
    ) -> Result<SessionHandle> {
        let SessionConfiguration {
            permission,
            effort,
            ephemeral,
            fork,
        } = configuration;
        let app = self.application(application_id)?;
        let connector = self.connector(provider)?;
        if (ephemeral
            && (!connector.supports_ephemeral_sessions()
                || options.resume_id.is_some()
                || fork.is_some()))
            || (fork.is_some() && (!connector.supports_turn_forks() || options.resume_id.is_some()))
        {
            return Err(AgentError::Unsupported("session history mode".into()));
        }
        self.validate_model(provider, options.model.as_deref())?;
        self.validate_effort(
            provider,
            options.model.as_deref(),
            effort,
            connector.can_configure_session_effort(),
        )?;
        if let Some(mode) = permission {
            self.validate_permission(provider, mode)?;
            if !connector
                .initial_permission_modes()
                .iter()
                .any(|choice| choice.id == mode)
            {
                return Err(AgentError::Unsupported("initial permission mode".into()));
            }
        }
        let cwd = self.validate_workspace(&options.cwd).await?;
        if let Some(id) = &options.resume_id {
            let owned = self.history.lock().await.iter().any(|s| {
                s.provider == provider && s.provider_session_id == *id && s.application_id == app
            });
            if !owned && !self.config.allow_all_history {
                return Err(AgentError::msg("Session does not belong to this application; provider-wide access requires host configuration"));
            }
            if let Some(live) = self
                .live
                .lock()
                .await
                .values()
                .find(|s| s.handle.provider == provider && s.handle.provider_session_id == *id)
            {
                if live.ephemeral {
                    return Err(AgentError::msg("Ephemeral sessions cannot be resumed"));
                }
                if self.config.agent_configuration.is_some()
                    || permission.is_some()
                    || effort.is_some()
                {
                    return Err(AgentError::msg(
                        "Close the active session before resuming with configuration",
                    ));
                }
                return Ok(live.handle.clone());
            }
        }
        let source = if let Some((id, _)) = fork {
            let source = self.session(id).await?;
            if source.handle.provider != provider
                || source.application_id != app
                || source.cwd != cwd
                || source.ephemeral
                || !connector
                    .can_fork_session(&source.handle.provider_session_id)
                    .await
            {
                return Err(AgentError::msg(
                    "Fork source is not available to this application",
                ));
            }
            Some(source)
        } else {
            None
        };
        let _source_guard = if let Some(source) = &source {
            let active = source.active.lock().await;
            if active.is_some() || source.closing.load(Ordering::Acquire) {
                return Err(AgentError::msg(
                    "Wait for the source conversation to finish",
                ));
            }
            Some(active)
        } else {
            None
        };
        let model = options.model.clone();
        let starting_permission = if let Some(default) = connector.starting_permission_default() {
            let requested = permission.or_else(|| {
                self.validate_permission(provider, default)
                    .is_ok()
                    .then_some(default)
            });
            let selected = requested
                .map(str::to_owned)
                .or_else(|| {
                    connector
                        .initial_permission_modes()
                        .into_iter()
                        .find(|mode| self.validate_permission(provider, &mode.id).is_ok())
                        .map(|mode| mode.id)
                })
                .ok_or_else(|| {
                    AgentError::msg("No starting permission policies are allowed by the host")
                })?;
            Some(selected)
        } else {
            None
        };
        let info = connector
            .create_with_history_mode(
                options,
                effort,
                starting_permission.as_deref(),
                ephemeral,
                source
                    .as_ref()
                    .zip(fork)
                    .map(|(source, (_, turn))| (source.handle.provider_session_id.as_str(), turn)),
            )
            .await?;
        let confirmed = async {
            if starting_permission.is_some() {
                return self.check();
            }
            if let Some(mode) = permission {
                let negotiated = connector
                    .permission_modes(&info.id)
                    .await
                    .ok_or_else(|| AgentError::Unsupported("initial permission mode".into()))?;
                if negotiated.active_mode != mode
                    && connector.set_permission_mode(&info.id, mode).await? != mode
                {
                    return Err(AgentError::msg(
                        "Provider did not confirm requested permission mode",
                    ));
                }
            }
            if self
                .provider_policy(provider)?
                .and_then(|policy| policy.permission_modes.as_ref())
                .is_some()
            {
                let confirmed = connector.permission_modes(&info.id).await.ok_or_else(|| {
                    AgentError::msg("Provider did not confirm an allowed permission mode")
                })?;
                self.validate_permission(provider, &confirmed.active_mode)?;
            }
            self.check()?;
            Ok(())
        }
        .await;
        if let Err(error) = confirmed {
            let _ = connector.close_session(&info.id).await;
            return Err(error);
        }
        let handle = SessionHandle {
            session_id: uuid::Uuid::new_v4().to_string(),
            provider_session_id: info.id.clone(),
            provider,
            capabilities: connector.capabilities(),
            resolved_model: connector.resolved_model(&info.id).await,
        };
        if !ephemeral {
            let mut history = self.history.lock().await;
            if !history.iter().any(|s| {
                s.provider == provider
                    && s.provider_session_id == info.id
                    && s.application_id == app
            }) {
                history.push(OwnedSession {
                    provider,
                    provider_session_id: info.id,
                    application_id: app.clone(),
                    title: info.title,
                    cwd: info.cwd,
                });
            }
            self.persist(&history).await?;
        }
        self.live.lock().await.insert(
            handle.session_id.clone(),
            Arc::new(Live {
                handle: handle.clone(),
                application_id: app,
                cwd,
                ephemeral,
                active: Mutex::new(None),
                closing: AtomicBool::new(false),
                model,
                starting_permission,
            }),
        );
        Ok(handle)
    }
    async fn validate_workspace(&self, path: &str) -> Result<PathBuf> {
        let cwd = tokio::fs::canonicalize(path).await?;
        if !cwd.is_dir() {
            return Err(AgentError::msg(
                "Session working directory must be a directory",
            ));
        }
        if !self.config.allowed_roots.is_empty() {
            let mut allowed = false;
            for root in &self.config.allowed_roots {
                if cwd.starts_with(tokio::fs::canonicalize(root).await?) {
                    allowed = true;
                    break;
                }
            }
            if !allowed {
                return Err(AgentError::msg(
                    "Working directory is outside the host's allowed roots",
                ));
            }
        }
        Ok(cwd)
    }
    async fn persist(&self, history: &[OwnedSession]) -> Result<()> {
        if let Some(path) = &self.config.history_path {
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let temporary = path.with_extension(format!("{}.tmp", uuid::Uuid::new_v4()));
            tokio::fs::write(&temporary, serde_json::to_vec_pretty(history)?).await?;
            if let Err(error) = tokio::fs::rename(&temporary, path).await {
                let _ = tokio::fs::remove_file(&temporary).await;
                return Err(error.into());
            }
        }
        Ok(())
    }
    pub async fn list_sessions(
        &self,
        provider: Provider,
        application_id: &str,
        all: bool,
    ) -> Result<Vec<OwnedSession>> {
        self.check()?;
        let app = self.application(application_id)?;
        self.provider_policy(provider)?;
        if !all {
            return Ok(self
                .history
                .lock()
                .await
                .iter()
                .filter(|s| s.provider == provider && s.application_id == app)
                .cloned()
                .collect());
        }
        if !self.config.allow_all_history {
            return Err(AgentError::msg(
                "Provider-wide history is disabled by the host",
            ));
        }
        Ok(self
            .connector(provider)?
            .list_sessions()
            .await?
            .into_iter()
            .map(|s| OwnedSession {
                provider,
                provider_session_id: s.id,
                application_id: app.clone(),
                title: s.title,
                cwd: s.cwd,
            })
            .collect())
    }
    async fn mutate_owned_history(
        &self,
        application_id: &str,
        provider: Provider,
        id: &str,
        action: HistoryAction,
    ) -> Result<()> {
        self.check()?;
        if !self.config.allow_desktop_history_sync || provider != Provider::Codex {
            return Err(AgentError::Unsupported("desktop history sync".into()));
        }
        let application = self.application(application_id)?;
        self.provider_policy(provider)?;
        let connector = self.connector(provider)?;
        let mut history = self.history.lock().await;
        let index = history
            .iter()
            .position(|entry| {
                entry.application_id == application
                    && entry.provider == provider
                    && entry.provider_session_id == id
            })
            .ok_or_else(|| AgentError::msg("Session does not belong to this application"))?;
        if self
            .live
            .lock()
            .await
            .values()
            .any(|live| live.handle.provider == provider && live.handle.provider_session_id == id)
        {
            return Err(AgentError::msg(
                "Close the live session before changing its stored history",
            ));
        }
        connector.mutate_history(id, action).await?;
        if action == HistoryAction::Delete {
            history.remove(index);
            self.persist(&history).await?;
        }
        Ok(())
    }
    async fn session(&self, id: &str) -> Result<Arc<Live>> {
        self.check()?;
        self.live
            .lock()
            .await
            .get(id)
            .filter(|live| !live.closing.load(Ordering::Acquire))
            .cloned()
            .ok_or_else(|| AgentError::msg("Unknown or closed session handle"))
    }
    /// Returns the provider-native choices for the currently live session.
    pub async fn permission_modes(&self, id: &str) -> Result<Option<SessionPermissions>> {
        let live = self.session(id).await?;
        if let Some(active_mode) = &live.starting_permission {
            let mut modes = self
                .connector(live.handle.provider)?
                .initial_permission_modes();
            modes.retain(|mode| {
                self.validate_permission(live.handle.provider, &mode.id)
                    .is_ok()
            });
            return Ok(Some(SessionPermissions {
                active_mode: active_mode.clone(),
                modes,
            }));
        }
        Ok(self
            .connector(live.handle.provider)?
            .permission_modes(&live.handle.provider_session_id)
            .await
            .map(|mut permissions| {
                permissions.modes.retain(|mode| {
                    self.validate_permission(live.handle.provider, &mode.id)
                        .is_ok()
                });
                permissions
            }))
    }

    /// Changes policy between turns and verifies the provider's acknowledgement.
    pub async fn set_permission_mode(&self, id: &str, mode: &str) -> Result<String> {
        let live = self.session(id).await?;
        let active = live.active.lock().await;
        self.session(id).await?;
        if active.is_some() {
            return Err(AgentError::msg(
                "Cannot change permissions during an active turn",
            ));
        }
        let connector = self.connector(live.handle.provider)?;
        if live.starting_permission.is_some() {
            return Err(AgentError::Unsupported(
                "Permission changes require a new session".into(),
            ));
        }
        self.validate_permission(live.handle.provider, mode)?;
        let session = &live.handle.provider_session_id;
        let permissions = connector
            .permission_modes(session)
            .await
            .ok_or_else(|| AgentError::Unsupported("session permission modes".into()))?;
        if !permissions.modes.iter().any(|choice| choice.id == mode) {
            return Err(AgentError::msg(
                "Permission mode is not available for this session",
            ));
        }
        let confirmed = connector.set_permission_mode(session, mode).await?;
        if confirmed != mode {
            return Err(AgentError::msg(
                "Provider did not confirm requested permission mode",
            ));
        }
        Ok(confirmed)
    }

    pub async fn send(&self, id: &str, prompt: Prompt, sink: EventSink) -> Result<()> {
        self.send_prepared(id, prompt, sink, |prompt| std::future::ready(Ok(prompt)))
            .await
    }
    /// Host work (e.g. artwork capture) runs inside the cancellable turn lifetime.
    pub async fn send_prepared<F, Fut>(
        &self,
        id: &str,
        prompt: Prompt,
        sink: EventSink,
        prepare: F,
    ) -> Result<()>
    where
        F: FnOnce(Prompt) -> Fut,
        Fut: std::future::Future<Output = Result<Prompt>>,
    {
        self.send_configured(id, prompt, sink, TurnConfiguration::default(), prepare)
            .await
    }
    async fn send_configured<F, Fut>(
        &self,
        id: &str,
        prompt: Prompt,
        sink: EventSink,
        mut configuration: TurnConfiguration,
        prepare: F,
    ) -> Result<()>
    where
        F: FnOnce(Prompt) -> Fut,
        Fut: std::future::Future<Output = Result<Prompt>>,
    {
        let live = self.session(id).await?;
        let provider = live.handle.provider;
        let connector = self.connector(provider)?.clone();
        if connector.can_configure_turn()
            && configuration.model.is_none()
            && self
                .provider_policy(provider)?
                .is_some_and(|policy| policy.models.is_some())
        {
            configuration.model.clone_from(&live.model);
        }
        let model = configuration.model.as_deref().or(live.model.as_deref());
        self.validate_model(provider, model)?;
        self.validate_effort(
            provider,
            model,
            configuration.effort.as_deref(),
            connector.can_configure_turn(),
        )?;
        if configuration.effort.is_some() && configuration.model.is_none() {
            return Err(AgentError::msg("An explicit model is required with effort"));
        }
        if let Some(speed) = configuration.speed.as_deref() {
            if !connector.can_configure_speed() || configuration.model.is_none() {
                return Err(AgentError::Unsupported(
                    "speed for the selected model and operation".into(),
                ));
            }
            let approved = self
                .provider_policy(provider)?
                .and_then(|policy| policy.models.as_ref());
            if speed != "default"
                && approved.is_some_and(|models| {
                    !models.iter().any(|entry| {
                        Some(entry.id.as_str()) == model
                            && entry.speeds.iter().any(|item| item.id == speed)
                    })
                })
            {
                return Err(AgentError::msg("Choose a speed tier approved by the host"));
            }
            if !connector.configuration_models().await?.iter().any(|entry| {
                Some(entry.id.as_str()) == model && entry.speeds.iter().any(|tier| tier.id == speed)
            }) {
                return Err(AgentError::msg("Speed tier is unavailable for this model"));
            }
        }
        if prompt.turn_id.trim().is_empty() || prompt.text.trim().is_empty() {
            return Err(AgentError::msg("Prompt and turn ID cannot be empty"));
        }
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        {
            let mut active = live.active.lock().await;
            self.session(id).await?;
            if active.is_some() {
                return Err(AgentError::msg("A turn is already running in this session"));
            }
            *active = Some(Active {
                turn: prompt.turn_id.clone(),
                cancel: cancel_tx,
            });
        }
        let provider_id = &live.handle.provider_session_id;
        let turn = &prompt.turn_id;
        let (events, mut receiver) = mpsc::unbounded_channel();
        let started = Arc::new(AtomicBool::new(false));
        let work_started = started.clone();
        let work = async {
            let prepared = prepare(prompt.clone()).await?;
            work_started.store(true, Ordering::Release);
            connector
                .send_configured(provider_id, prepared, events, configuration)
                .await
        };
        tokio::pin!(work);
        let mut terminal = None;
        let result = loop {
            tokio::select! {biased;
                _=cancel_rx.changed()=>{
                    if started.load(Ordering::Acquire) {
                        // Keep polling send while cancellation runs: connectors must
                        // finish in-flight starts, settle requests and drain output.
                        // OpenCode waits for model or tool activity before it can abort.
                        let timeout = match live.handle.provider {
                            Provider::Opencode => Duration::from_secs(30),
                            _ => Duration::from_secs(5),
                        };
                        let cleanup=tokio::time::timeout(timeout,async {
                            tokio::join!(connector.cancel(provider_id),&mut work)
                        }).await;
                        if !matches!(cleanup,Ok((Ok(()),_))) {
                            let _=tokio::time::timeout(Duration::from_secs(3),connector.dispose()).await;
                            break Err(AgentError::msg("Provider cancellation did not finish; connector disposed"));
                        }
                    }
                    terminal=Some(EventKind::Completed{status:"stopped".into(),error:None});break Ok(());
                },
                result=&mut work=>{break result;},
                event=receiver.recv()=>{if let Some(mut event)=event {if event.session_id==*provider_id&&event.turn_id==*turn {if matches!(event.event,EventKind::Completed{..}){terminal=Some(event.event);}else if terminal.is_none(){event.session_id=id.into();let _=sink.send(event);}}}}
            }
        };
        while let Ok(mut event) = receiver.try_recv() {
            if event.session_id == *provider_id && event.turn_id == *turn {
                if matches!(event.event, EventKind::Completed { .. }) {
                    if terminal.is_none() {
                        terminal = Some(event.event);
                    }
                } else if terminal.is_none() {
                    event.session_id = id.into();
                    let _ = sink.send(event);
                }
            }
        }
        if let Err(error) = &result {
            terminal = Some(EventKind::Completed {
                status: "error".into(),
                error: Some(error.to_string()),
            });
        }
        let event = terminal.unwrap_or(EventKind::Completed {
            status: "complete".into(),
            error: None,
        });
        let mut active = live.active.lock().await;
        active.take();
        if live.closing.load(Ordering::Acquire) && !self.disposed.load(Ordering::Acquire) {
            let _ = self.release_session(id, &live).await;
        }
        emit(&sink, id, turn, event);
        result
    }
    pub async fn respond(
        &self,
        id: &str,
        turn: &str,
        request_id: &str,
        response: InteractionResponse,
    ) -> Result<()> {
        let live = self.session(id).await?;
        if !live
            .active
            .lock()
            .await
            .as_ref()
            .is_some_and(|a| a.turn == turn)
        {
            return Err(AgentError::msg("Interaction belongs to an inactive turn"));
        }
        self.connector(live.handle.provider)?
            .respond(&live.handle.provider_session_id, request_id, response)
            .await
    }
    pub async fn cancel(&self, id: &str, turn: Option<&str>) -> Result<()> {
        let live = self.session(id).await?;
        let active = live.active.lock().await;
        if let Some(active) = active.as_ref() {
            if turn.is_some_and(|turn| turn != active.turn) {
                return Err(AgentError::msg("Cancel belongs to a different turn"));
            }
            let _ = active.cancel.send(true);
        }
        Ok(())
    }
    pub async fn close_session(&self, id: &str) -> Result<()> {
        let live = self.session(id).await?;
        let active = live.active.lock().await;
        self.session(id).await?;
        let native_cleanup =
            self.config.agent_configuration.is_some() || live.starting_permission.is_some();
        if native_cleanup {
            // Keep the provider ID reserved until its native resources have been released.
            live.closing.store(true, Ordering::Release);
        } else {
            self.live.lock().await.remove(id);
        }
        if let Some(active) = active.as_ref() {
            let _ = active.cancel.send(true);
        } else if native_cleanup {
            self.release_session(id, &live).await?;
        }
        Ok(())
    }
    async fn release_session(&self, id: &str, live: &Live) -> Result<()> {
        self.connector(live.handle.provider)?
            .close_session(&live.handle.provider_session_id)
            .await?;
        self.live.lock().await.remove(id);
        Ok(())
    }
    pub async fn dispose(&self) -> Result<()> {
        if self.disposed.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let live: Vec<_> = self.live.lock().await.drain().map(|(_, s)| s).collect();
        for session in live {
            if let Some(active) = session.active.lock().await.as_ref() {
                let _ = active.cancel.send(true);
            }
        }
        for connector in self.connectors.values() {
            let _ = connector.dispose().await;
        }
        Ok(())
    }
    pub async fn handle(&self, method: &str, params: Value, sink: EventSink) -> Result<Value> {
        fn field<'a>(params: &'a Value, name: &str) -> Result<&'a str> {
            params[name]
                .as_str()
                .ok_or_else(|| AgentError::msg(format!("Missing {name}")))
        }
        match method {
            "initialize" | "connector/capabilities" => Ok(self.capabilities()),
            "configuration/list" => {
                self.configuration(
                    field(&params, "applicationId")?,
                    params["catalogWorkspace"].as_str(),
                )
                .await
            }
            "session/create" => {
                let provider: Provider = serde_json::from_value(params["provider"].clone())?;
                let options: SessionOptions = serde_json::from_value(params.clone())?;
                let fork = params
                    .get("fork")
                    .map(|fork| {
                        Ok::<_, AgentError>((
                            field(fork, "sessionId")?,
                            field(fork, "throughTurnId")?,
                        ))
                    })
                    .transpose()?;
                let ephemeral = params["ephemeral"] == true;
                let handle = self
                    .create_session_with_configuration(
                        provider,
                        field(&params, "applicationId")?,
                        options,
                        SessionConfiguration {
                            permission: params["permissionMode"].as_str(),
                            effort: params["effort"].as_str(),
                            ephemeral,
                            fork,
                        },
                    )
                    .await?;
                let mut result = serde_json::to_value(&handle)?;
                result["ephemeral"] = json!(ephemeral);
                result["canFork"] = json!(
                    !ephemeral
                        && self
                            .connector(provider)?
                            .can_fork_session(&handle.provider_session_id)
                            .await
                );
                if let Some(permissions) = self.permission_modes(&handle.session_id).await? {
                    result["permissions"] = serde_json::to_value(permissions)?;
                    if self
                        .session(&handle.session_id)
                        .await?
                        .starting_permission
                        .is_some()
                    {
                        result["permissions"]["change"] = json!("newSession");
                    }
                }
                Ok(result)
            }
            "session/setPermissionMode" => {
                let active = self
                    .set_permission_mode(field(&params, "sessionId")?, field(&params, "mode")?)
                    .await?;
                Ok(json!({"activeMode": active}))
            }
            "session/list" => {
                let provider: Provider = serde_json::from_value(params["provider"].clone())?;
                Ok(serde_json::to_value(
                    self.list_sessions(
                        provider,
                        field(&params, "applicationId")?,
                        params["scope"] == "all",
                    )
                    .await?,
                )?)
            }
            "models/list" => {
                let live = self.session(field(&params, "sessionId")?).await?;
                if let Some(models) = self
                    .provider_policy(live.handle.provider)?
                    .and_then(|policy| policy.models.as_ref())
                {
                    let choices: Vec<_> = models
                        .iter()
                        .map(|model| AgentModel {
                            id: model.id.clone(),
                            label: model.label.clone(),
                        })
                        .collect();
                    return Ok(serde_json::to_value(choices)?);
                }
                Ok(serde_json::to_value(
                    self.connector(live.handle.provider)?
                        .list_models(&live.handle.provider_session_id)
                        .await?,
                )?)
            }
            "turn/send" => {
                let mut prompt: Prompt = serde_json::from_value(params.clone())?;
                let configuration = serde_json::from_value(params.clone())?;
                let uploads = file_uploads(&params)?;
                if !uploads.is_empty() && prompt.text.trim().is_empty() {
                    prompt.text = "See the attached file(s).".into();
                }
                let directory = if uploads.is_empty() {
                    None
                } else {
                    Some(
                        tempfile::Builder::new()
                            .prefix("frame-attachments-")
                            .tempdir()?,
                    )
                };
                let staging = directory.as_ref().map(|dir| dir.path().to_path_buf());
                self.send_configured(
                    field(&params, "sessionId")?,
                    prompt,
                    sink,
                    configuration,
                    |prompt| async move {
                        match staging {
                            Some(path) => stage_uploads(prompt, &path, uploads).await,
                            None => Ok(prompt),
                        }
                    },
                )
                .await?;
                Ok(Value::Null)
            }
            "turn/cancel" => {
                self.cancel(field(&params, "sessionId")?, params["turnId"].as_str())
                    .await?;
                Ok(Value::Null)
            }
            "interaction/respond" => {
                self.respond(
                    field(&params, "sessionId")?,
                    field(&params, "turnId")?,
                    field(&params, "requestId")?,
                    serde_json::from_value(params["response"].clone())?,
                )
                .await?;
                Ok(Value::Null)
            }
            "session/archive" | "session/unarchive" | "session/delete" => {
                let action = match method {
                    "session/archive" => HistoryAction::Archive,
                    "session/unarchive" => HistoryAction::Unarchive,
                    _ => HistoryAction::Delete,
                };
                self.mutate_owned_history(
                    field(&params, "applicationId")?,
                    serde_json::from_value(params["provider"].clone())?,
                    field(&params, "providerSessionId")?,
                    action,
                )
                .await?;
                Ok(Value::Null)
            }
            "session/close" => {
                self.close_session(field(&params, "sessionId")?).await?;
                Ok(Value::Null)
            }
            "shutdown" => {
                self.dispose().await?;
                Ok(Value::Null)
            }
            _ => Err(AgentError::Unsupported(format!("Method {method}"))),
        }
    }
}

/// Lossless uploads are separate from legacy host-defined references.
#[derive(Deserialize)]
struct FileUpload {
    name: String,
    data: String,
}

fn file_uploads(params: &Value) -> Result<Vec<FileUpload>> {
    let mut uploads = Vec::new();
    let mut encoded_size = 0;
    const MAX_ENCODED: usize = (7 * 1024 * 1024 / 3 + 1) * 4 + 32 * 4;
    for reference in params["references"].as_array().into_iter().flatten() {
        if reference["encoding"] != "base64" {
            continue;
        }
        let upload: FileUpload = serde_json::from_value(reference.clone())?;
        encoded_size += upload.data.len();
        if encoded_size > MAX_ENCODED || uploads.len() >= 32 {
            return Err(AgentError::msg(
                "A message can attach up to 32 files totaling 7 MiB",
            ));
        }
        uploads.push(upload);
    }
    Ok(uploads)
}

async fn stage_uploads(
    mut prompt: Prompt,
    directory: &std::path::Path,
    uploads: Vec<FileUpload>,
) -> Result<Prompt> {
    const MAX_BYTES: usize = 7 * 1024 * 1024;
    let mut bytes_received = 0;
    let mut staged = Vec::new();
    for (index, upload) in uploads.into_iter().enumerate() {
        let bytes = STANDARD
            .decode(&upload.data)
            .map_err(|_| AgentError::msg("Invalid attachment encoding"))?;
        bytes_received += bytes.len();
        if bytes_received > MAX_BYTES {
            return Err(AgentError::msg("Attachments exceed 7 MiB"));
        }

        // The client supplies a display name only. The host assigns every path.
        let extension = upload
            .name
            .rsplit_once('.')
            .map(|(_, suffix)| suffix)
            .filter(|suffix| {
                !suffix.is_empty()
                    && suffix.len() <= 12
                    && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            });
        let mut path = directory.join(format!("upload-{}", index + 1));
        if let Some(extension) = extension {
            path.set_extension(extension);
        }
        tokio::fs::write(&path, &bytes).await?;
        let path = path.to_string_lossy().into_owned();
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            prompt.images.push(PromptImage {
                name: upload.name,
                path,
                data: upload.data,
            });
        } else {
            staged.push(format!("- {} at {}", json!(upload.name), json!(path)));
        }
    }
    if !staged.is_empty() {
        prompt
            .text
            .push_str("\n\nUser attachments (available for this turn):\n");
        prompt.text.push_str(&staged.join("\n"));
    }
    Ok(prompt)
}

#[cfg(test)]
mod file_upload_tests {
    use super::*;

    #[tokio::test]
    async fn stages_original_document_bytes_and_detects_png_without_using_client_paths() {
        let directory = tempfile::tempdir().unwrap();
        let document = b"PK\x03\x04\x00\xff";
        let png = b"\x89PNG\r\n\x1a\nunchanged";
        let uploads = file_uploads(&json!({
            "references": [
                {"name":"../payload.docx", "data":STANDARD.encode(document),"encoding":"base64"},
                {"name":"example.png", "data":STANDARD.encode(png),"encoding":"base64"},
                {"name":"legacy-ref", "data":"ignored"}
            ]
        }))
        .unwrap();
        let prompt = stage_uploads(
            Prompt {
                text: "Read these".into(),
                turn_id: "turn".into(),
                images: Vec::new(),
            },
            directory.path(),
            uploads,
        )
        .await
        .unwrap();

        assert_eq!(
            std::fs::read(directory.path().join("upload-1.docx")).unwrap(),
            document
        );
        assert!(prompt.text.contains("upload-1.docx"));
        assert_eq!(prompt.images.len(), 1);
        assert_eq!(std::fs::read(&prompt.images[0].path).unwrap(), png);
        assert_eq!(STANDARD.decode(&prompt.images[0].data).unwrap(), png);
    }
}
