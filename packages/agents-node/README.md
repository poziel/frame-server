# @poziel/frame-agent-connectors

Run Frame Server’s Codex, Claude Code, Gemini, GitHub Copilot, and OpenCode connectors from Node.js 22 or later. The package starts an application-supplied `frame-agent-server` binary and exposes its existing JSONL transport. See the [local build and runnable example](https://github.com/poziel/frame-server/tree/main/examples/agent-hosts).

```js
import {AgentHost} from '@poziel/frame-agent-connectors';

const host = await AgentHost.start({
  executable: '/absolute/path/to/frame-agent-server',
  configPath: '/absolute/path/to/agents.json',
});

try {
  const unsubscribe = host.subscribe((chunk) => process.stdout.write(chunk));
  await host.write(JSON.stringify({id: 1, method: 'initialize', params: {}}) + '\n');
  await host.dispose();
  unsubscribe();
} finally {
  await host.dispose();
}
```

Each write forwards the caller’s JSONL chunk. Each subscription receives UTF-8 text that can split or combine frames. Frame’s `createJsonLineAgentConnection(host)` handles framing and correlates requests and events. Browser renderers need a trusted host bridge. Observe `host.completion` and dispose the Frame connection on process exit. Keep output subscriptions active through host disposal to receive the final frames. Subscribers should return promptly.

The application supplies the executable, configuration, provider setup, and authorization. See the [shared protocol and provider setup](https://github.com/poziel/frame-server/tree/main/packages/agents-rust#host-protocol).
