import {execFile, spawn} from 'node:child_process';
import {join} from 'node:path';
import {promisify} from 'node:util';

const shutdownTimeoutMs = 20000;
const terminationTimeoutMs = 5000;
const windowsTreeTimeoutMs = 12000;
const execute = promisify(execFile);

/** Owns one Frame Server process and forwards its JSONL byte stream as text. */
export class AgentHost {
  #process;
  #listeners = new Set();
  #closed = false;
  #disposal;
  #completion;

  /** Use start() so the process is known to have launched before use. */
  constructor(child, onStderr) {
    this.#process = child;
    this.#completion = new Promise((resolve) => {
      child.once('close', (code) => {
        this.#closed = true;
        this.#listeners.clear();
        resolve(code);
      });
    });

    // A write callback handles its own failure. Stream errors can also arrive
    // after the peer exits, without an outstanding write callback.
    child.stdin.on('error', () => {});
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', (chunk) => this.#notify(this.#listeners, chunk));
    child.stderr.setEncoding('utf8');
    child.stderr.on('data', (chunk) => {
      if (onStderr) this.#notify([onStderr], chunk);
    });
  }

  static async start({executable = 'frame-agent-server', configPath, onStderr} = {}) {
    const args = configPath === undefined ? [] : ['--config', configPath];
    const child = spawn(executable, args, {
      // POSIX descendants stay in the owned process group by default.
      detached: process.platform !== 'win32',
      shell: false,
      windowsHide: true,
      stdio: ['pipe', 'pipe', 'pipe'],
    });
    const host = new AgentHost(child, onStderr);
    await new Promise((resolve, reject) => {
      child.once('spawn', resolve);
      // A process error can also be emitted by a later kill attempt.
      child.on('error', reject);
    });
    return host;
  }

  get completion() {
    return this.#completion;
  }

  async write(chunk) {
    if (this.#closed || this.#process.stdin.destroyed) {
      throw new Error('Agent host is closed');
    }
    await new Promise((resolve, reject) => {
      this.#process.stdin.write(chunk, 'utf8', (error) => {
        if (error) reject(error);
        else resolve();
      });
    });
  }

  subscribe(listener) {
    if (this.#closed) throw new Error('Agent host is closed');
    const subscription = (chunk) => listener(chunk);
    this.#listeners.add(subscription);
    return () => this.#listeners.delete(subscription);
  }

  dispose() {
    this.#disposal ??= this.#dispose();
    return this.#disposal;
  }

  async #dispose() {
    this.#closed = true;
    this.#process.stdin.end();
    if (await exitsWithin(this.#completion, shutdownTimeoutMs)) return;
    const terminationError = await terminateProcessTree(this.#process);
    if (!(await exitsWithin(this.#completion, terminationTimeoutMs))) {
      // The process can exit while a descendant retains a redirected pipe.
      this.#process.stdout.destroy();
      this.#process.stderr.destroy();
      throw new Error('Agent host process or its output did not close', {
        cause: terminationError,
      });
    }
    if (terminationError) throw terminationError;
  }

  #notify(listeners, chunk) {
    for (const listener of [...listeners]) {
      try {
        listener(chunk);
      } catch {
        // Subscriber failures do not interrupt other subscribers or the transport.
      }
    }
  }
}

async function terminateProcessTree(child) {
  const {pid} = child;
  const exited = () => child.exitCode !== null || child.signalCode !== null;
  if (!pid || exited()) return;

  try {
    if (process.platform === 'win32') {
      const taskkill = join(process.env.SystemRoot ?? 'C:/Windows', 'System32', 'taskkill.exe');
      await execute(taskkill, ['/PID', String(pid), '/T', '/F'], {
        timeout: windowsTreeTimeoutMs,
        windowsHide: true,
      });
    } else {
      process.kill(-pid, 'SIGKILL');
    }
  } catch (error) {
    if (exited()) return;
    child.kill('SIGKILL');
    return new Error('Agent host process tree did not terminate', {cause: error});
  }
}

async function exitsWithin(completion, milliseconds) {
  let timer;
  try {
    return await Promise.race([
      completion.then(() => true),
      new Promise((resolve) => {
        timer = setTimeout(() => resolve(false), milliseconds);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}
