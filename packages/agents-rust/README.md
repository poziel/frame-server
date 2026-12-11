<p align="center">
  <img src="https://raw.githubusercontent.com/poziel/frame/main/assets/frame.svg" alt="Frame logo" width="72" height="72">
</p>

<h1 align="center">frame-agent-connectors</h1>

<p align="center">Connect local AI agent tools to your Rust application.</p>

<p align="center">
  <a href="https://crates.io/crates/frame-agent-connectors"><img src="https://img.shields.io/crates/v/frame-agent-connectors?style=flat" alt="Version on crates.io"></a>
  <a href="https://docs.rs/frame-agent-connectors"><img src="https://img.shields.io/docsrs/frame-agent-connectors?style=flat" alt="API documentation"></a>
  <a href="https://github.com/poziel/frame-server/blob/main/LICENSE"><img src="https://img.shields.io/github/license/poziel/frame-server?style=flat" alt="MIT license"></a>
</p>

Embed Codex, Claude Agent SDK, Gemini CLI, GitHub Copilot SDK, and OpenCode
connectors through a shared Rust runtime, or run the optional
`frame-agent-server` JSONL executable. Provider connections and events are
independent of any UI framework.

Your application supplies credentials, provider tools, authorization, and
process lifecycle. Frame applications can connect this runtime to their
[chat module](https://github.com/poziel/frame/tree/main/packages/core/src/modules/chat)
through a host-owned transport.

## Install

Add the public crates.io package to your Rust application:

```toml
[dependencies]
frame-agent-connectors = "0.1.1"
```

No registry account or download token is required. Provider authentication is
configured separately by your application.

## Embed the runtime

For the following example, also add Tokio:

```toml
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

```rust
use frame_agent_connectors::runtime::{AgentRuntime, RuntimeConfig};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = AgentRuntime::new(RuntimeConfig::default()).await?;
    println!("{}", runtime.capabilities());
    runtime.dispose().await?;
    Ok(())
}
```

This prints connector capabilities without starting a provider or authenticating.
Creating a connector or starting the host executable does not start a provider.
Explicit session creation, provider-wide history requests, and subsequent
operations can start or contact the selected provider.

## Run the optional host executable

To install the executable from crates.io with Rust/Cargo:

```sh
cargo install frame-agent-connectors --version 0.1.1 --locked
frame-agent-server --help
```

Applications embedding the library do not need the executable. Hosts using it
must distribute the compiled binary, any selected provider executables, and
Claude's helper and Python environment explicitly.

To run from a repository checkout instead:

```sh
cargo run -p frame-agent-connectors --bin frame-agent-server -- --help
```

## Download a source archive

The [v0.1.1 GitHub Release](https://github.com/poziel/frame-server/releases/tag/v0.1.1)
also provides [frame-agent-connectors-0.1.1.crate](https://github.com/poziel/frame-server/releases/download/v0.1.1/frame-agent-connectors-0.1.1.crate).
Download it into your application's directory and extract it:

```sh
tar -xf frame-agent-connectors-0.1.1.crate
```

```toml
[dependencies]
frame-agent-connectors = { path = "frame-agent-connectors-0.1.1" }
```

This is a source package, not a prebuilt executable. Cargo resolves third-party
dependencies when building. It also contains the Claude Python helper and its
requirements file.

## Configure providers

| Provider   | Required host setup                                                                            | Transport                                                  | Resume / provider-wide history                                                 |
| ---------- | ---------------------------------------------------------------------------------------------- | ---------------------------------------------------------- | ------------------------------------------------------------------------------ |
| `codex`    | Installed `codex` CLI with app-server support and host-managed credentials                     | `codex app-server`, bidirectional JSONL                    | Both                                                                           |
| `claude`   | Python 3.10+, requirements below, and Claude SDK authentication configured by the host         | Python bridge using the official Claude Agent SDK          | Both; SDK history API must be available                                        |
| `gemini`   | Installed Gemini CLI with ACP support and host-managed credentials                             | `gemini --acp`, ACP v1                                     | Resume only when the server advertises `loadSession`; no provider-wide listing |
| `copilot`  | Installed `copilot` CLI compatible with the pinned official Rust SDK; host-managed credentials | Official Rust SDK 2.0.1 using protocol 4 and an explicit CLI path | Both                                                                           |
| `opencode` | An already running `opencode serve` instance                                                   | HTTP and `/event` SSE                                      | Both                                                                           |

Claude requires an explicit Python package installation. From the repository root:

```powershell
python -m venv packages/agents-rust/.venv
packages/agents-rust/.venv/Scripts/python.exe -m pip install -r packages/agents-rust/python/requirements.txt
```

The requirement is pinned in [python/requirements.txt](https://github.com/poziel/frame-server/blob/main/packages/agents-rust/python/requirements.txt). On Unix, use `.venv/bin/python`. Set `connectors.claude.python` to that interpreter. Distribute [frame_claude_agent.py](https://github.com/poziel/frame-server/blob/main/packages/agents-rust/python/frame_claude_agent.py) alongside your application and set `helper` to its absolute path; the default helper path points into this source checkout at build time.

Create a host-owned configuration file and pass `--config PATH`:

```json
{
  "applicationId": "my-app",
  "historyPath": "D:/AppData/my-app/agent-sessions.json",
  "allowedRoots": ["D:/Projects"],
  "allowAllHistory": false,
  "connectors": {
    "claude": {
      "python": "D:/Tools/agent-python/Scripts/python.exe",
      "helper": "D:/Apps/my-app/frame_claude_agent.py"
    },
    "opencode": {
      "endpoint": "http://127.0.0.1:4096"
    }
  }
}
```

Replace the example paths with existing host paths. `allowedRoots` bounds canonical session working directories. `applicationId` pins the application identity accepted by the runtime. The optional ownership registry records sessions created or resumed through this runtime. Without `historyPath`, that registry lasts only for the current process. Application history is the default; provider-wide history and adopting unowned provider sessions require `allowAllHistory: true`.

Connector settings are `executable`, `args`, `env`, `endpoint`, `bearerToken`, `python`, and `helper`. Use only settings supported by the selected connector:

Hosts may also supply `mcpServers`, a map of stdio server names to
`{ "command": "absolute executable", "args": [], "env": {} }`. These are forwarded
to Codex thread configuration, Claude SDK session options, Gemini ACP session
creation/loading, Copilot SDK session configuration, and OpenCode's dynamic MCP
endpoint. OpenCode registration is scoped to the session working directory;
use an isolated host working directory and unique names for document-bound tools.
Disposal disconnects those named OpenCode MCP servers while leaving the external
server running. No provider's persistent user configuration is written.

- Codex and Gemini use `executable` or the named CLI on `PATH`. Nonempty `args` replace their default arguments.
- Claude uses `python`, then `executable`, then `python` on `PATH`. Nonempty `args` replace the helper invocation.
- Copilot uses `executable` or `copilot` on `PATH`; `args` are additional CLI arguments. The connector selects an explicit program and does not ask the SDK to download or resolve a bundled CLI.
- Child-process connectors forward `env`. Their processes also inherit the host environment.
- OpenCode uses `endpoint`, defaulting to `http://127.0.0.1:4096`. It does not launch or stop the external server. `bearerToken` supports a host's bearer-authenticated endpoint. OpenCode's own Basic authentication can be supplied explicitly through `env.OPENCODE_SERVER_PASSWORD` and optional `env.OPENCODE_SERVER_USERNAME` (default `opencode`). Bearer authentication takes precedence. These entries configure HTTP authentication; they do not spawn a process or modify environment variables.

## Host protocol

Connect the binary's stdin/stdout to a host transport. Stdout carries one JSON object per line. Requests have an `id`, `method`, and `params`; responses carry the same `id` and either `result` or `error.message`. IDs allow concurrent requests, including approval replies and cancellation while a turn is streaming.

A session creation request:

```json
{"id":1,"method":"session/create","params":{"provider":"codex","applicationId":"my-app","cwd":"D:/Projects/example"}}
```

The result includes a runtime `sessionId`, the durable `providerSessionId`, provider name, and capabilities. Use the runtime handle for turn and interaction methods; use the durable provider ID as `resumeId` when creating a resumed session.

| Method                                 | Parameters                                                                       |
| -------------------------------------- | -------------------------------------------------------------------------------- |
| `initialize`, `connector/capabilities` | `{}`                                                                             |
| `session/create`                       | `provider`, `applicationId`, `cwd`; optional `model`, `systemPrompt`, `resumeId` |
| `session/list`                         | `provider`, `applicationId`; optional `scope: "all"`                             |
| `turn/send`                            | `sessionId`, `turnId`, `text`; optional `images`                                 |
| `turn/cancel`                          | `sessionId`; optional `turnId`                                                   |
| `interaction/respond`                  | `sessionId`, `turnId`, `requestId`, `response`                                   |
| `session/close`                        | `sessionId`                                                                      |
| `models/list`                          | `sessionId` of an already connected session                                      |
| `shutdown`                             | `{}`                                                                             |

Notifications have `method: "event"` and `params` containing `sessionId`, `turnId`, and a typed event. Message phases are `intermediate` or `final`. Events include text, thinking, activities, approvals, questions, artifacts, status, provider metadata, and terminal completion. Subscribe before sending a prompt. A turn's request remains pending while events stream; handle events and responses independently.

Approval responses are `{ "type": "approval", "decision": "allow" }` or `"deny"`. Question responses are `{ "type": "answers", "answers": [{ "questionId": "...", "choiceIds": ["..."], "customText": "..." }] }`; omit custom text for an offered choice. `{ "type": "cancel" }` cancels an interaction. Offered choices and custom-answer permissions are validated before forwarding answers.

Codex granular permission approval grants exactly the requested permission profile for the current turn; denial grants an empty profile. No connector automatically approves an interaction. Codex secret questions require a separate host UI and are rejected by this adapter.

### Session permission modes

The host can set `connectors.claude.enableSessionPermissionModes: true` to expose
Claude's Default and Accept Edits modes to compatible clients. The SDK must
support session mode changes. App-only sessions never advertise this capability.
Other providers continue to use their configured policies.

An enabled `session/create` response includes `permissions` with `activeMode` and
`modes`. Call `session/setPermissionMode` with a live `sessionId` and an advertised
`mode` while the session is idle. The response reports `activeMode` after the
provider accepts the change. Tool approvals still belong to individual turns.

### Starting permission policies

Set \`enableSessionPermissionModes\` on a trusted connector to offer starting
policies for Codex, Copilot, Gemini-compatible ACP, or OpenCode. Use the
\`agentConfiguration\` permission allowlist to narrow choices. The runtime applies
the selected mode before letting a session send prompts. Starting modes
return \`permissions.change: "newSession"\` and reject live changes.

| Connector | Starting choices |
| --- | --- |
| Codex | Read-only with approval, or read-only without escalation. Routine sandboxed reads need no additional grants. Frame uses the read-only sandbox on each turn. |
| Copilot | Ask on approval requests, or decline all SDK permission requests. The SDK and host still control operations that do not generate a request. |
| Gemini-compatible ACP | Ask on approval requests, or decline all ACP permission requests. The client's choice retains the configured agent policy for operations that do not generate a request. |
| OpenCode | Use configured rules, or block tools with a native session deny rule. The server must confirm the rule before Frame accepts the session. |

Claude's existing live permission controls keep their idle behavior. The
new starting choices do not enable unprompted approvals or replace an
application's existing tool allowlist. Working-directory restrictions are
session placement checks, rather than a subprocess filesystem sandbox.

### AI configuration catalog

Set the optional host-owned `agentConfiguration` map to enable
`configuration/list` and restrict the runtime to the listed providers.
The request takes the same trusted `applicationId` as `session/create`.
An entry can supply a model allowlist with native effort IDs and a permission
mode allowlist. An explicit model list requires an approved model at session
creation. Effort choices on an allowlisted model require an explicit effort
where the adapter applies it. Leaving a model list out enables discovery
where supported. Hosts can supply choices for connectors whose model catalogs
are available only after session creation.

```json
{
  "connectors": {"claude": {"enableSessionPermissionModes": true}},
  "agentConfiguration": {
    "codex": {},
    "claude": {
      "models": [{"id": "your-model-id", "label": "Your model", "efforts": ["low", "high"]}],
      "permissionModes": ["default", "acceptEdits"]
    },
    "gemini": {},
    "copilot": {},
    "opencode": {}
  }
}
```

Copilot’s model catalog can advertise Auto separately from named models. Frame
Server includes Auto when the runtime offers it and applies explicit reasoning
effort through Copilot’s session effort API.

The response includes provider IDs, models and their efforts, permission
choices, and the supported timing of model and effort changes. The same
policy governs session creation, live permission changes, and turn overrides.
Hosts can pass an authorized working directory as `catalogWorkspace` on
`configuration/list` to discover model choices that require a provider
connection before the first chat. Explicit host model allowlists take
precedence. Discovery sends no prompts and registers no Frame conversation.

Providers advertise `ephemeralSessions` in `configuration/list`. Send
`ephemeral: true` on `session/create` to require native local transcript
suppression and omit the session from Frame Server's ownership registry. Codex
and Claude Code implement this mode. A successful response explicitly confirms
`ephemeral: true`. Temporary sessions cannot be resumed or forked.

A session that returns `canFork: true` emits `providerTurnId` metadata for
completed turns when it has a verified native boundary. Create a new session
with `fork: {sessionId, throughTurnId}` to copy an idle, owned session through
that boundary. The source remains intact. Codex and compatible Claude Agent SDK
versions implement this operation.

Use optional `permissionMode` on `session/create` for the requested initial
mode. Permission modes still require the applicable connector opt-in and are
confirmed by the provider. The app can use `model` and `effort` on
`turn/send` when the connector advertises next-turn changes. Session-scoped
effort goes on `session/create` with an explicit model. The npm and NuGet
hosts forward these fields through the same JSONL transport.

Codex models can advertise a separate list of speed tiers. Pass an advertised
speed ID as the optional `speed` field on `turn/send` with an explicit model.
Frame Server applies it only to that turn. The `default` tier requests standard
speed. With a host model allowlist, opt a model into accelerated tiers by
including the approved IDs in its `speeds` array (for example
`[{"id":"priority","label":"Fast"}]`). The catalog intersects those IDs
with the native model catalog.

## Frame integration and boundaries

Use `createJsonLineAgentConnection` with a host-provided `AgentLineTransport`, then `createAgentChatSession` with that connection and session options. These helpers do not spawn native processes or register shell views. The resulting chat can be embedded or registered explicitly using the existing chat view API.

The host owns process startup, credentials, the requested working directory, and artifact access. Local artifact paths remain metadata until the application's `resolveArtifact` authorizes and exposes them. Copilot file-edit artifacts and OpenCode file parts preserve paths; they do not turn native paths into browser `file:` URLs. Raw provider metadata is retained for details the common chat model does not represent.

One active turn is allowed per runtime session. Cancellation stops the active turn; session close removes the runtime handle while retaining provider history. Runtime disposal stops owned connections/processes and settles outstanding work. The OpenCode server remains externally owned.

Native session history is authoritative. The chat adapter rejects local clear/rewind/history replacement; create a new session for a new conversation. Text and image prompts are supported. Hosts supply validated PNG images as `images: [{ name, path, data }]`, where `path` is an app-owned immutable snapshot and `data` is base64 PNG. Codex/Copilot use snapshot paths; Claude/Gemini/OpenCode receive image content. Hosts own decoding, limits, file access and snapshot lifetime. Text documents can be incorporated into the prompt. This does not enable arbitrary filesystem access from chat attachments. Gemini does not expose questions or artifacts through this adapter. Codex and Claude do not expose normalized artifacts. Capabilities describe connector support, not model availability or credential validity.

## Verification

From the repository root:

```powershell
cargo test -p frame-agent-connectors
python -m unittest discover -s packages/agents-rust/python -p 'test_*.py'
```

Rust process-wire tests use Python from `FRAME_TEST_PYTHON` or `python` on `PATH`. They run strict offline fake peers. HTTP tests use loopback mock servers; Copilot callback tests use the SDK types without starting its runtime. The Python helper suite supplies a fake SDK and does not require installing Claude's SDK.

OpenCode's installed 1.19.3 server schema was inspected locally without prompts. Automated checks cover protocol framing, event mapping, scoped interactions, cancellation, and lifecycle behavior. They do not establish successful authentication, model access, real inference, or compatibility with every installed CLI version. Provider setup and a deliberately authorized live prompt remain host acceptance work.

### Embedded app tool policy

Hosts can force `ConnectorConfig.app_tools_only` (`appToolsOnly` in JSON) and
supply `appToolNames` alongside their owned `mcpServers`. Codex disables ambient
integrations and external execution features with a read-only execution sandbox;
Claude disables built-ins, inherited settings and external tool permissions;
Copilot uses exact source-qualified MCP tool names; OpenCode requires confirmed
deny-by-default session permissions. These restrictions do not replace an OS
sandbox around an untrusted provider executable. Model inference/authentication
still contact the provider. Gemini ACP rejects app-only sessions before starting
its CLI because this connector has no verified built-in tool ceiling. Ordinary
Frame Server hosts retain the existing behavior unless they opt into this policy.

[API documentation](https://docs.rs/frame-agent-connectors) ·
[Frame Server](https://github.com/poziel/frame-server) ·
[Contributing](https://github.com/poziel/frame-server/blob/main/CONTRIBUTING.md) ·
[Security](https://github.com/poziel/frame-server/blob/main/SECURITY.md) ·
[MIT license](https://github.com/poziel/frame-server/blob/main/LICENSE)

## Optional embedded Tauri adapter

Enable this crate's `tauri` Cargo feature and implement `tauri::AgentHost`.
Register `.plugin(frame_agent_connectors::tauri::init(MyAgentHost))` and grant
`frame-agent-connectors:default` only to trusted local webviews.

The plugin routes request/disconnect operations and window-close callbacks.
Your implementation must check native `AgentContext.webview` ownership,
authorize operations, and dispose the corresponding runtimes in `disconnect`
and `close_window`. Await application-wide runtime disposal on application
exit. Runtime identifiers are not authorization credentials.

Keep setup in an explicit application-owned command: load provider settings,
choose allowed roots/tools, construct an `Arc<AgentRuntime>`, and wire its
events through `tauri::event_sink(runtime.clone(), events)`. Receiver failure
disposes the runtime. Setup creates no provider session; an explicit request
does that. The host retains any application resources while requests run.

The frontend's `connectTauriAgent` from `@frame/tauri/agents` accepts that
setup command and supplies reusable requests, event subscriptions, and
idempotent disposal. Application-specific prompt preparation and tool policy
remain in the host. The library and JSONL executable remain available without
enabling Tauri. Use local Cargo path dependencies until this feature is released.
