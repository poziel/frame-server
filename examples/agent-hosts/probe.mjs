import {spawn} from 'node:child_process';
import {randomUUID} from 'node:crypto';
import {once} from 'node:events';
import {createInterface} from 'node:readline';

const [provider, cwd, applicationId, executable, ...args] = process.argv.slice(2);
if (!provider || !cwd || !applicationId || !executable) {
  throw new Error('Usage: node probe.mjs <provider|capabilities> <cwd> <app-id> <relay executable> [relay args]');
}

const relay = spawn(executable, args, {
  stdio: ['pipe', 'pipe', 'inherit'],
  signal: AbortSignal.timeout(120000),
  windowsHide: true,
});
const frames = createInterface({input: relay.stdout})[Symbol.asyncIterator]();
const exited = once(relay, 'close');
exited.catch(() => {});
// A peer that exits before reading all of its input can close the pipe.
relay.stdin.on('error', () => {});

let id = 0;
function send(method, params) {
  const requestId = ++id;
  relay.stdin.write(JSON.stringify({id: requestId, method, params}) + '\n');
  return requestId;
}

async function nextFrame() {
  const frame = await frames.next();
  if (frame.done) {
    const [code] = await exited;
    throw new Error(`Agent relay closed before completing the request (exit ${code})`);
  }
  const value = JSON.parse(frame.value);
  if (value.error) throw new Error(value.error.message);
  return value;
}

try {
  if (provider === 'capabilities') {
    send('initialize', {});
    console.log(JSON.stringify((await nextFrame()).result, null, 2));
  } else {
    const sessionRequestId = send('session/create', {provider, cwd, applicationId});
    const session = await nextFrame();
    if (session.id !== sessionRequestId) throw new Error('Missing session response');
    const {sessionId} = session.result;
    const turnId = randomUUID();
    const turnRequestId = send('turn/send', {
      sessionId,
      turnId,
      text: 'Respond with a short Markdown greeting. Do not use any tools.',
    });

    let complete = false;
    let replied = false;
    while (!complete || !replied) {
      const frame = await nextFrame();
      if (frame.id === turnRequestId) replied = true;
      if (frame.method !== 'event') continue;
      const event = frame.params;
      if (event.sessionId !== sessionId || event.turnId !== turnId) continue;
      if (event.type === 'message' || event.type === 'completed') {
        console.log(JSON.stringify(event));
      }
      if (event.type === 'approval' || event.type === 'questions') {
        send('interaction/respond', {
          sessionId, turnId, requestId: event.requestId, response: {type: 'cancel'},
        });
      }
      if (event.type === 'completed') {
        if (event.error) throw new Error(event.error);
        complete = true;
      }
    }
  }
} finally {
  relay.stdin.end();
  const [code] = await exited;
  if (code !== 0) process.exitCode = 1;
}
