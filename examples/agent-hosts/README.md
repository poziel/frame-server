# Node.js and .NET agent hosts

Both packages run a host-supplied `frame-agent-server` executable and forward the [Rust JSONL protocol](../../packages/agents-rust/README.md#host-protocol). Session, turn, interaction, and event fields have the same names and values in all three languages. The shared engine owns all provider SDK integration. Build the Rust server from this checkout to use the corresponding provider implementation.

## Build and install locally

Use Rust/Cargo, Node.js 22 or later with npm, and the .NET 8 SDK or later with .NET 8 reference packs and runtime installed. Run these PowerShell commands from the Frame Server root.

```powershell
$artifacts = New-Item -ItemType Directory -Force .ai-workspace/agent-host-packages
cargo build --locked -p frame-agent-connectors --bin frame-agent-server
npm pack ./packages/agents-node --pack-destination $artifacts.FullName
dotnet pack packages/agents-dotnet/Frame.AgentConnectors.csproj -c Release -o $artifacts.FullName

$npmPackage = Join-Path $artifacts.FullName 'poziel-frame-agent-connectors-0.1.0.tgz'
npm install --prefix examples/agent-hosts/node --offline --no-save --package-lock=false $npmPackage
dotnet restore examples/agent-hosts/dotnet/Relay.csproj --source $artifacts.FullName --packages (Join-Path $artifacts.FullName 'nuget-cache')
dotnet build examples/agent-hosts/dotnet/Relay.csproj --no-restore
```

For Unix, use the same build commands in your shell and omit `.exe` from the server path. npm and NuGet packages contain the host library. Distribute the server executable for your deployment platform and supply any required provider executables or helpers separately.

## Open a session and stream a reply

Create a host-owned JSON config with an `applicationId`, the allowed workspace roots, and provider settings. Use the [Rust provider setup and configuration](../../packages/agents-rust/README.md#configure-providers) for both examples. Pass the same application ID and an allowed working directory. The local test directory can be empty. Do not put credentials or provider configuration under renderer control.

```powershell
$server = (Resolve-Path target/debug/frame-agent-server.exe).Path
$workspace = (New-Item -ItemType Directory -Force .ai-workspace/test-project).FullName
$config = Join-Path (Get-Location).Path '.ai-workspace/agents.example.json'
@{ applicationId = 'frame-example'; allowedRoots = @($workspace) } |
  ConvertTo-Json | Set-Content -Encoding utf8NoBOM $config
$relay = 'examples/agent-hosts/dotnet/bin/Debug/net8.0/Relay.dll'

node examples/agent-hosts/probe.mjs codex $workspace frame-example node examples/agent-hosts/node/relay.mjs $server $config
node examples/agent-hosts/probe.mjs codex $workspace frame-example dotnet $relay $server $config
```

Repeat with `claude`, `gemini`, `copilot`, or `opencode`. Sign in to each provider and add its connector configuration before trying it. The config above uses the default Codex executable on PATH. Gemini can use a compatible ACP executable and arguments through `connectors.gemini`, as in the Rust runtime. OpenCode uses the external server configured in `connectors.opencode`. The probe prints streaming message events and cancels unexpected tool interactions. `capabilities` in place of `codex` checks all five connectors without starting a provider.

## Connect the transport to Frame

In a Node.js host that can provide the transport directly, pass the `AgentHost` instance to `createJsonLineAgentConnection` from `@frame/core/modules/chat`. For a separate renderer or a .NET application, use your host’s IPC to bridge `write` and `subscribe` to the backend. Forward chunks in order. On process completion or IPC disconnect, dispose the Frame connection so pending calls are rejected. Then use `createAgentChatSession` with the resulting connection and host-authorized session settings. The relay examples illustrate both transport directions without opening a network listener.

The host remains responsible for authorizing every renderer request, assigning application identity, restricting working directories, and authorizing artifact access. Cancellation and tool decisions are forwarded to the same provider connectors. The [provider matrix](../../packages/agents-rust/README.md#configure-providers) and [session permission modes](../../packages/agents-rust/README.md#session-permission-modes) apply to both runtimes.
