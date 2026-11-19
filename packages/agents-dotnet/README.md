# Frame.AgentConnectors

Run Frame Server’s Codex, Claude Code, Gemini, GitHub Copilot, and OpenCode connectors from .NET 8 or later. The package starts an application-supplied `frame-agent-server` binary and exposes its existing JSONL transport. See the [local build and runnable example](https://github.com/poziel/frame-server/tree/main/examples/agent-hosts).

```cs
using Frame.AgentConnectors;

await using var host = AgentHost.Start(new AgentHostOptions
{
    Executable = "/absolute/path/to/frame-agent-server",
    ConfigPath = "/absolute/path/to/agents.json",
});

var unsubscribe = host.Subscribe(Console.Write);
await host.WriteAsync("""{"id":1,"method":"initialize","params":{}}""" + "\n");
await host.DisposeAsync();
unsubscribe();
```

Each write forwards the caller’s JSONL chunk. Each subscription receives UTF-8 text that can split or combine frames. Bridge `WriteAsync` and `Subscribe` to Frame’s `AgentLineTransport` from trusted application code. Observe `host.Completion` and dispose the Frame connection on process exit. Keep output subscriptions active through host disposal to receive the final frames. Subscribers should return promptly.

The application supplies the executable, configuration, provider setup, and authorization. See the [shared protocol and provider setup](https://github.com/poziel/frame-server/tree/main/packages/agents-rust#host-protocol).
