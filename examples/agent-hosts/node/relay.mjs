import {AgentHost} from '@poziel/frame-agent-connectors';

const [, , executable, configPath] = process.argv;
if (!executable || !configPath) {
  throw new Error('Usage: node relay.mjs <frame-agent-server> <config.json>');
}

const input = process.stdin.setEncoding('utf8');
const host = await AgentHost.start({
  executable,
  configPath,
  onStderr: (chunk) => process.stderr.write(chunk),
});
const output = process.stdout;
const stopInput = () => input.destroy();
let outputError;
output.on('error', (error) => {
  outputError = error;
  stopInput();
});
host.subscribe((chunk) => {
  if (outputError) return;
  output.write(chunk);
  if (output.writableLength > 8 * 1024 * 1024) {
    outputError = new Error('Example relay output backlog exceeded 8 MiB');
    stopInput();
  }
});

const writing = (async () => {
  for await (const chunk of input) {
    await host.write(chunk);
  }
})();
try {
  await Promise.race([writing, host.completion]);
} finally {
  stopInput();
  await host.dispose();
}
if (outputError) throw outputError;
process.exitCode = await host.completion ?? 1;
