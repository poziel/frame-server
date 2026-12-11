use async_trait::async_trait;
use frame_agent_connectors::{
    runtime::{AgentRuntime, RuntimeConfig},
    types::*,
};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};
use tokio::sync::{mpsc, Notify};

#[derive(Default)]
struct Fake {
    created: AtomicUsize,
    cancelled: AtomicUsize,
    release: Notify,
    cleaned: AtomicUsize,
    disposed: AtomicUsize,
    history_actions: std::sync::Mutex<Vec<HistoryAction>>,
    permission_updates: std::sync::Mutex<HashMap<String, String>>,
    configured_turn: std::sync::Mutex<Option<TurnConfiguration>>,
    reject_mode: AtomicBool,
    closed: AtomicUsize,
    hold_close: AtomicBool,
    starting_only: AtomicBool,
    starting_policy: std::sync::Mutex<Option<String>>,
    closing: Notify,
    finish_close: Notify,
}
#[async_trait]
impl AgentConnector for Fake {
    fn provider(&self) -> Provider {
        Provider::Codex
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            resume: true,
            ..Default::default()
        }
    }
    async fn create_session(&self, options: SessionOptions) -> Result<SessionInfo> {
        Ok(SessionInfo {
            id: options.resume_id.unwrap_or_else(|| {
                format!("session-{}", self.created.fetch_add(1, Ordering::SeqCst))
            }),
            title: Some("Test".into()),
            cwd: Some(options.cwd),
        })
    }
    fn starting_permission_default(&self) -> Option<&'static str> {
        self.starting_only.load(Ordering::SeqCst).then_some("ask")
    }
    async fn create_with_starting_permission(
        &self,
        options: SessionOptions,
        effort: Option<&str>,
        permission: Option<&str>,
    ) -> Result<SessionInfo> {
        if effort.is_some() {
            return Err(AgentError::Unsupported("fixture session effort".into()));
        }
        *self.starting_policy.lock().unwrap() = permission.map(str::to_owned);
        self.create_session(options).await
    }
    fn initial_permission_modes(&self) -> Vec<PermissionMode> {
        ["ask", "edit"]
            .into_iter()
            .map(|id| PermissionMode {
                id: id.into(),
                label: id.into(),
                description: None,
            })
            .collect()
    }
    async fn permission_modes(&self, session: &str) -> Option<SessionPermissions> {
        Some(SessionPermissions {
            active_mode: self
                .permission_updates
                .lock()
                .unwrap()
                .get(session)
                .cloned()
                .unwrap_or_else(|| "ask".into()),
            modes: self.initial_permission_modes(),
        })
    }
    async fn set_permission_mode(&self, session: &str, mode: &str) -> Result<String> {
        if self.reject_mode.load(Ordering::SeqCst) {
            return Err(AgentError::msg("Provider declined mode"));
        }
        self.permission_updates
            .lock()
            .unwrap()
            .insert(session.into(), mode.into());
        Ok(mode.into())
    }
    fn can_configure_turn(&self) -> bool {
        true
    }
    async fn send_configured(
        &self,
        session: &str,
        prompt: Prompt,
        sink: EventSink,
        configuration: TurnConfiguration,
    ) -> Result<()> {
        *self.configured_turn.lock().unwrap() = Some(configuration);
        self.send(session, prompt, sink).await
    }
    async fn send(&self, session: &str, prompt: Prompt, sink: EventSink) -> Result<()> {
        emit(
            &sink,
            "other-session",
            &prompt.turn_id,
            EventKind::Status {
                message: "wrong".into(),
            },
        );
        emit(
            &sink,
            session,
            "old-turn",
            EventKind::Status {
                message: "wrong".into(),
            },
        );
        emit(
            &sink,
            session,
            &prompt.turn_id,
            EventKind::Message {
                id: "m".into(),
                text: prompt.text.clone(),
                phase: "final".into(),
                delta: false,
            },
        );
        if prompt.text == "wait" {
            self.release.notified().await;
            tokio::task::yield_now().await;
            self.cleaned.fetch_add(1, Ordering::SeqCst);
        }
        if prompt.text == "stuck" {
            std::future::pending::<()>().await;
        }
        emit(
            &sink,
            session,
            &prompt.turn_id,
            EventKind::Completed {
                status: "complete".into(),
                error: None,
            },
        );
        emit(
            &sink,
            session,
            &prompt.turn_id,
            EventKind::Completed {
                status: "complete".into(),
                error: None,
            },
        );
        Ok(())
    }
    async fn respond(&self, _: &str, _: &str, _: InteractionResponse) -> Result<()> {
        Ok(())
    }
    async fn cancel(&self, _: &str) -> Result<()> {
        self.cancelled.fetch_add(1, Ordering::SeqCst);
        self.release.notify_one();
        Ok(())
    }
    async fn mutate_history(&self, _: &str, action: HistoryAction) -> Result<()> {
        self.history_actions.lock().unwrap().push(action);
        Ok(())
    }
    async fn close_session(&self, _: &str) -> Result<()> {
        self.closed.fetch_add(1, Ordering::SeqCst);
        if self.hold_close.load(Ordering::SeqCst) {
            self.closing.notify_one();
            self.finish_close.notified().await;
        }
        Ok(())
    }
    async fn dispose(&self) -> Result<()> {
        self.disposed.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
fn connectors(fake: Arc<Fake>) -> HashMap<Provider, Arc<dyn AgentConnector>> {
    let mut map: HashMap<Provider, Arc<dyn AgentConnector>> = HashMap::new();
    map.insert(Provider::Codex, fake);
    map
}
fn options(cwd: &std::path::Path) -> SessionOptions {
    SessionOptions {
        cwd: cwd.to_string_lossy().into(),
        model: None,
        system_prompt: None,
        resume_id: None,
    }
}

#[tokio::test]
async fn permission_modes_are_scoped_to_a_live_idle_session() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Arc::new(
        AgentRuntime::with_connectors(
            RuntimeConfig::default(),
            connectors(Arc::new(Fake::default())),
        )
        .await
        .unwrap(),
    );
    let (sink, mut events) = mpsc::unbounded_channel();
    let created = runtime
        .handle(
            "session/create",
            serde_json::json!({
                "provider": "codex", "applicationId": "test", "cwd": dir.path(),
            }),
            sink.clone(),
        )
        .await
        .unwrap();
    let id = created["sessionId"].as_str().unwrap();
    assert_eq!(created["permissions"]["activeMode"], "ask");
    assert!(runtime.set_permission_mode(id, "full").await.is_err());
    let sibling = runtime
        .create_session(Provider::Codex, "test", options(dir.path()))
        .await
        .unwrap();
    let reply = runtime
        .handle(
            "session/setPermissionMode",
            serde_json::json!({
                "sessionId": id, "mode": "edit",
            }),
            sink.clone(),
        )
        .await
        .unwrap();
    assert_eq!(reply["activeMode"], "edit");
    assert_eq!(
        runtime
            .permission_modes(&sibling.session_id)
            .await
            .unwrap()
            .unwrap()
            .active_mode,
        "ask"
    );

    let turn = tokio::spawn({
        let runtime = runtime.clone();
        let id = id.to_owned();
        async move {
            runtime
                .send(
                    &id,
                    Prompt {
                        turn_id: "active".into(),
                        text: "wait".into(),
                        images: vec![],
                    },
                    sink,
                )
                .await
        }
    });
    events.recv().await.unwrap();
    assert!(runtime.set_permission_mode(id, "ask").await.is_err());
    runtime.close_session(id).await.unwrap();
    turn.await.unwrap().unwrap();
    assert!(runtime.set_permission_mode(id, "ask").await.is_err());
    runtime.dispose().await.unwrap();
}

#[tokio::test]
async fn stop_during_host_preparation_never_starts_the_provider_turn() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let runtime = Arc::new(
        AgentRuntime::with_connectors(RuntimeConfig::default(), connectors(fake.clone()))
            .await
            .unwrap(),
    );
    let session = runtime
        .create_session(Provider::Codex, "pixen", options(dir.path()))
        .await
        .unwrap();
    let (sink, mut receiver) = mpsc::unbounded_channel();
    let preparing = Arc::new(Notify::new());
    let ready = preparing.clone();
    let running = runtime.clone();
    let id = session.session_id.clone();
    let task = tokio::spawn(async move {
        running
            .send_prepared(
                &id,
                Prompt {
                    text: "draw".into(),
                    turn_id: "preparing".into(),
                    images: vec![],
                },
                sink,
                move |prompt| async move {
                    ready.notify_one();
                    std::future::pending::<()>().await;
                    Ok(prompt)
                },
            )
            .await
    });
    preparing.notified().await;
    runtime
        .cancel(&session.session_id, Some("preparing"))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(1), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let event = receiver.recv().await.unwrap();
    assert!(matches!(event.event,EventKind::Completed{status,..} if status=="stopped"));
    assert!(
        receiver.try_recv().is_err(),
        "No messages may be generated after a preprocessing stop"
    );
    assert_eq!(fake.cancelled.load(Ordering::SeqCst), 0);
    runtime.dispose().await.unwrap();
}

#[tokio::test]
async fn ownership_persists_and_foreign_history_needs_explicit_host_permission() {
    let dir = tempfile::tempdir().unwrap();
    let config = RuntimeConfig {
        history_path: Some(dir.path().join("history.json")),
        ..Default::default()
    };
    let fake = Arc::new(Fake::default());
    let runtime = AgentRuntime::with_connectors(config.clone(), connectors(fake.clone()))
        .await
        .unwrap();
    assert_eq!(fake.created.load(Ordering::SeqCst), 0);
    let session = runtime
        .create_session(Provider::Codex, "pixloom", options(dir.path()))
        .await
        .unwrap();
    assert_eq!(
        runtime
            .list_sessions(Provider::Codex, "pixloom", false)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        runtime
            .list_sessions(Provider::Codex, "other", false)
            .await
            .unwrap()
            .len(),
        0
    );
    assert!(runtime
        .list_sessions(Provider::Codex, "pixloom", true)
        .await
        .is_err());
    let mut foreign = options(dir.path());
    foreign.resume_id = Some(session.provider_session_id.clone());
    assert!(runtime
        .create_session(Provider::Codex, "other", foreign)
        .await
        .is_err());
    runtime.dispose().await.unwrap();
    let reloaded = AgentRuntime::with_connectors(config, connectors(fake))
        .await
        .unwrap();
    let mut owned = options(dir.path());
    owned.resume_id = Some(session.provider_session_id);
    assert!(reloaded
        .create_session(Provider::Codex, "pixloom", owned)
        .await
        .is_ok());
}

#[tokio::test]
async fn desktop_history_mutations_require_opt_in_and_an_owned_closed_session() {
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let mut config = RuntimeConfig {
        history_path: Some(dir.path().join("history.json")),
        ..Default::default()
    };
    let fake = Arc::new(Fake::default());
    let runtime = AgentRuntime::with_connectors(config.clone(), connectors(fake.clone()))
        .await
        .unwrap();
    let session = runtime
        .create_session(Provider::Codex, "frame", options(dir.path()))
        .await
        .unwrap();
    runtime.close_session(&session.session_id).await.unwrap();
    let (sink, _) = mpsc::unbounded_channel();
    let request = json!({"applicationId":"frame","provider":"codex","providerSessionId":session.provider_session_id});
    assert!(runtime
        .handle("session/archive", request.clone(), sink.clone())
        .await
        .is_err());
    runtime.dispose().await.unwrap();

    config.allow_desktop_history_sync = true;
    let runtime = AgentRuntime::with_connectors(config, connectors(fake.clone()))
        .await
        .unwrap();
    let mut foreign = request.clone();
    foreign["applicationId"] = json!("other");
    assert!(runtime
        .handle("session/delete", foreign, sink.clone())
        .await
        .is_err());
    let mut resume = options(dir.path());
    resume.resume_id = Some(session.provider_session_id);
    let live = runtime
        .create_session(Provider::Codex, "frame", resume)
        .await
        .unwrap();
    assert!(runtime
        .handle("session/archive", request.clone(), sink.clone())
        .await
        .is_err());
    runtime.close_session(&live.session_id).await.unwrap();
    for method in ["session/archive", "session/unarchive", "session/delete"] {
        runtime
            .handle(method, request.clone(), sink.clone())
            .await
            .unwrap();
    }
    assert!(runtime
        .handle("session/delete", request, sink)
        .await
        .is_err());
    assert_eq!(
        fake.history_actions.lock().unwrap().as_slice(),
        &[
            HistoryAction::Archive,
            HistoryAction::Unarchive,
            HistoryAction::Delete
        ]
    );
    assert!(runtime
        .list_sessions(Provider::Codex, "frame", false)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn frames_are_scoped_and_each_turn_completes_once() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = AgentRuntime::with_connectors(
        RuntimeConfig::default(),
        connectors(Arc::new(Fake::default())),
    )
    .await
    .unwrap();
    let session = runtime
        .create_session(Provider::Codex, "app", options(dir.path()))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    runtime
        .send(
            &session.session_id,
            Prompt {
                images: vec![],
                text: "Hello".into(),
                turn_id: "turn".into(),
            },
            tx,
        )
        .await
        .unwrap();
    let first = rx.recv().await.unwrap();
    let last = rx.recv().await.unwrap();
    assert_eq!(first.session_id, session.session_id);
    assert!(matches!(first.event, EventKind::Message { .. }));
    assert!(matches!(last.event, EventKind::Completed { .. }));
    assert!(rx.try_recv().is_err());
    assert!(runtime
        .respond(
            &session.session_id,
            "turn",
            "req",
            InteractionResponse::Cancel
        )
        .await
        .is_err());
}

#[tokio::test]
async fn cancel_unblocks_turn_rejects_wrong_turn_and_allows_next_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let runtime = Arc::new(
        AgentRuntime::with_connectors(RuntimeConfig::default(), connectors(fake.clone()))
            .await
            .unwrap(),
    );
    let session = runtime
        .create_session(Provider::Codex, "app", options(dir.path()))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let task = {
        let runtime = runtime.clone();
        let id = session.session_id.clone();
        tokio::spawn(async move {
            runtime
                .send(
                    &id,
                    Prompt {
                        images: vec![],
                        text: "wait".into(),
                        turn_id: "turn".into(),
                    },
                    tx,
                )
                .await
        })
    };
    rx.recv().await.unwrap();
    assert!(runtime
        .cancel(&session.session_id, Some("wrong"))
        .await
        .is_err());
    let (tx, _) = mpsc::unbounded_channel();
    assert!(runtime
        .send(
            &session.session_id,
            Prompt {
                images: vec![],
                text: "duplicate".into(),
                turn_id: "other".into()
            },
            tx
        )
        .await
        .is_err());
    runtime
        .cancel(&session.session_id, Some("turn"))
        .await
        .unwrap();
    task.await.unwrap().unwrap();
    assert!(
        matches!(rx.recv().await.unwrap().event,EventKind::Completed{status,..} if status=="stopped")
    );
    assert_eq!(fake.cancelled.load(Ordering::SeqCst), 1);
    assert_eq!(fake.cleaned.load(Ordering::SeqCst), 1);
    let (tx, _) = mpsc::unbounded_channel();
    runtime
        .send(
            &session.session_id,
            Prompt {
                images: vec![],
                text: "next".into(),
                turn_id: "next".into(),
            },
            tx,
        )
        .await
        .unwrap();
    runtime.close_session(&session.session_id).await.unwrap();
    assert!(runtime.cancel(&session.session_id, None).await.is_err());
}

#[tokio::test]
async fn configured_application_and_roots_are_enforced_before_provider_start() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let runtime = AgentRuntime::with_connectors(
        RuntimeConfig {
            application_id: Some("pixloom".into()),
            allowed_roots: vec![root.path().into()],
            ..Default::default()
        },
        connectors(fake.clone()),
    )
    .await
    .unwrap();
    assert!(runtime
        .create_session(Provider::Codex, "other", options(root.path()))
        .await
        .is_err());
    assert!(runtime
        .create_session(Provider::Codex, "pixloom", options(outside.path()))
        .await
        .is_err());
    assert_eq!(fake.created.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn stalled_cancellation_disposes_provider_before_releasing_turn() {
    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let runtime = Arc::new(
        AgentRuntime::with_connectors(RuntimeConfig::default(), connectors(fake.clone()))
            .await
            .unwrap(),
    );
    let session = runtime
        .create_session(Provider::Codex, "app", options(dir.path()))
        .await
        .unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let task = {
        let runtime = runtime.clone();
        let id = session.session_id.clone();
        tokio::spawn(async move {
            runtime
                .send(
                    &id,
                    Prompt {
                        images: vec![],
                        text: "stuck".into(),
                        turn_id: "t".into(),
                    },
                    tx,
                )
                .await
        })
    };
    rx.recv().await.unwrap();
    runtime
        .cancel(&session.session_id, Some("t"))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(7), task)
            .await
            .unwrap()
            .unwrap()
            .is_err()
    );
    assert_eq!(fake.disposed.load(Ordering::SeqCst), 1);
    assert!(
        matches!(rx.recv().await.unwrap().event,EventKind::Completed{status,..} if status=="error")
    );
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn configuration_allowlists_apply_to_catalog_sessions_and_turns() {
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let config = serde_json::from_value(json!({
        "applicationId":"test",
        "agentConfiguration":{
            "codex":{"models":[{"id":"approved","label":"Approved","efforts":["medium"]}],
                "permissionModes":["ask"]}
        }
    }))
    .unwrap();
    let fake = Arc::new(Fake::default());
    let runtime = AgentRuntime::with_connectors(config, connectors(fake.clone()))
        .await
        .unwrap();
    let (sink, _events) = mpsc::unbounded_channel();
    let catalog = runtime
        .handle(
            "configuration/list",
            json!({"applicationId":"test"}),
            sink.clone(),
        )
        .await
        .unwrap();
    assert_eq!(catalog[0]["id"], "codex");
    assert_eq!(catalog[0]["modelChange"], "nextTurn");
    assert_eq!(catalog[0]["effortChange"], "nextTurn");
    assert_eq!(catalog[0]["models"][0]["effortRequired"], true);
    let mut request =
        json!({"provider":"claude","applicationId":"test","cwd":dir.path(),"model":"approved"});
    for (field, value) in [
        ("provider", "claude"),
        ("model", "unapproved"),
        ("permissionMode", "edit"),
    ] {
        let mut rejected =
            json!({"provider":"codex","applicationId":"test","cwd":dir.path(),"model":"approved"});
        rejected[field] = json!(value);
        assert!(runtime
            .handle("session/create", rejected, sink.clone())
            .await
            .is_err());
    }
    assert_eq!(fake.created.load(Ordering::SeqCst), 0);
    request["provider"] = json!("codex");
    request["permissionMode"] = json!("ask");
    let session = runtime
        .handle("session/create", request, sink.clone())
        .await
        .unwrap();
    assert_eq!(session["permissions"]["activeMode"], "ask");
    assert_eq!(session["permissions"]["modes"].as_array().unwrap().len(), 1);
    let id = session["sessionId"].as_str().unwrap();
    assert!(runtime.set_permission_mode(id, "edit").await.is_err());
    let mut turn =
        json!({"sessionId":id,"turnId":"turn","text":"hi","model":"approved","effort":"high"});
    assert!(runtime
        .handle("turn/send", turn.clone(), sink.clone())
        .await
        .is_err());
    turn["effort"] = json!("medium");
    runtime.handle("turn/send", turn, sink).await.unwrap();
    let recorded = fake.configured_turn.lock().unwrap();
    assert_eq!(
        recorded.as_ref().unwrap().model.as_deref(),
        Some("approved")
    );
    assert_eq!(recorded.as_ref().unwrap().effort.as_deref(), Some("medium"));
}

#[tokio::test]
async fn initial_permission_rejection_does_not_leave_a_live_session() {
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.reject_mode.store(true, Ordering::SeqCst);
    let runtime = AgentRuntime::with_connectors(RuntimeConfig::default(), connectors(fake.clone()))
        .await
        .unwrap();
    let (sink, _events) = mpsc::unbounded_channel();
    let mut request = json!({"provider":"codex","applicationId":"test","cwd":dir.path(),"permissionMode":"unknown"});
    assert!(runtime
        .handle("session/create", request.clone(), sink.clone())
        .await
        .is_err());
    assert_eq!(fake.created.load(Ordering::SeqCst), 0);
    request["permissionMode"] = json!("edit");
    assert!(runtime
        .handle("session/create", request, sink)
        .await
        .is_err());
    assert_eq!(fake.created.load(Ordering::SeqCst), 1);
    assert_eq!(fake.closed.load(Ordering::SeqCst), 1);
    assert!(runtime
        .list_sessions(Provider::Codex, "test", false)
        .await
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn configured_resume_waits_for_native_close() {
    use serde_json::json;
    use std::time::Duration;

    let dir = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    fake.hold_close.store(true, Ordering::SeqCst);
    let config = serde_json::from_value(json!({"agentConfiguration":{"codex":{}}})).unwrap();
    let runtime = Arc::new(
        AgentRuntime::with_connectors(config, connectors(fake.clone()))
            .await
            .unwrap(),
    );
    let session = runtime
        .create_session(Provider::Codex, "test", options(dir.path()))
        .await
        .unwrap();
    let (sink, mut events) = mpsc::unbounded_channel();
    let id = session.session_id.clone();
    let sending = tokio::spawn({
        let runtime = runtime.clone();
        async move {
            runtime
                .send(
                    &id,
                    Prompt {
                        text: "wait".into(),
                        turn_id: "turn".into(),
                        images: vec![],
                    },
                    sink,
                )
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(2), events.recv())
        .await
        .unwrap()
        .unwrap();
    runtime.close_session(&session.session_id).await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), fake.closing.notified())
        .await
        .unwrap();
    let mut resume = options(dir.path());
    resume.resume_id = Some(session.provider_session_id.clone());
    assert!(runtime
        .create_session(Provider::Codex, "test", resume.clone())
        .await
        .is_err());
    fake.finish_close.notify_one();
    tokio::time::timeout(Duration::from_secs(2), sending)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let resumed = runtime
        .create_session(Provider::Codex, "test", resume)
        .await
        .unwrap();
    assert_eq!(resumed.provider_session_id, session.provider_session_id);
    assert_ne!(resumed.session_id, session.session_id);
}

#[tokio::test]
async fn starting_policy_is_filtered_and_applied_before_session_creation() {
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let config = serde_json::from_value(json!({
        "applicationId":"test",
        "agentConfiguration":{"codex":{"permissionModes":["edit"]}}
    }))
    .unwrap();
    let fake = Arc::new(Fake::default());
    fake.starting_only.store(true, Ordering::SeqCst);
    let runtime = AgentRuntime::with_connectors(config, connectors(fake.clone()))
        .await
        .unwrap();
    let (sink, _events) = mpsc::unbounded_channel();
    let catalog = runtime
        .handle(
            "configuration/list",
            json!({"applicationId":"test"}),
            sink.clone(),
        )
        .await
        .unwrap();
    assert_eq!(catalog[0]["permissionChange"], "newSession");
    assert_eq!(catalog[0]["defaultPermission"], "edit");

    let mut request = json!({"provider":"codex","applicationId":"test","cwd":dir.path()});
    request["permissionMode"] = json!("ask");
    assert!(runtime
        .handle("session/create", request.clone(), sink.clone())
        .await
        .is_err());
    assert_eq!(fake.created.load(Ordering::SeqCst), 0);
    request.as_object_mut().unwrap().remove("permissionMode");
    let session = runtime
        .handle("session/create", request, sink.clone())
        .await
        .unwrap();
    assert_eq!(session["permissions"]["change"], "newSession");
    assert_eq!(session["permissions"]["activeMode"], "edit");
    assert_eq!(
        fake.starting_policy.lock().unwrap().as_deref(),
        Some("edit")
    );
    let id = session["sessionId"].as_str().unwrap();
    assert!(runtime.set_permission_mode(id, "edit").await.is_err());
    assert!(fake.permission_updates.lock().unwrap().is_empty());
}

#[tokio::test]
async fn starting_policy_releases_native_session_before_resume() {
    use serde_json::json;

    let dir = tempfile::tempdir().unwrap();
    let config = serde_json::from_value(json!({"applicationId":"test"})).unwrap();
    let fake = Arc::new(Fake::default());
    fake.starting_only.store(true, Ordering::SeqCst);
    let runtime = AgentRuntime::with_connectors(config, connectors(fake.clone()))
        .await
        .unwrap();
    let (sink, _events) = mpsc::unbounded_channel();
    let mut request = json!({
        "provider":"codex",
        "applicationId":"test",
        "cwd":dir.path(),
        "permissionMode":"edit"
    });
    let session = runtime
        .handle("session/create", request.clone(), sink.clone())
        .await
        .unwrap();
    runtime
        .close_session(session["sessionId"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(fake.closed.load(Ordering::SeqCst), 1);

    request["resumeId"] = session["providerSessionId"].clone();
    request["permissionMode"] = json!("ask");
    let resumed = runtime
        .handle("session/create", request, sink)
        .await
        .unwrap();
    assert_eq!(resumed["providerSessionId"], session["providerSessionId"]);
    assert_ne!(resumed["sessionId"], session["sessionId"]);
    assert_eq!(resumed["permissions"]["activeMode"], "ask");
    assert_eq!(fake.starting_policy.lock().unwrap().as_deref(), Some("ask"));
}
