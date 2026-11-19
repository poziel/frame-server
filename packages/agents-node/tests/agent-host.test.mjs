import assert from 'node:assert/strict';
import {join} from 'node:path';
import {tmpdir} from 'node:os';
import {test} from 'node:test';
import {AgentHost} from '../src/index.mjs';

test('drains UTF-8 output and separate diagnostics on EOF', async () => {
  let output = '';
  let diagnostics = '';
  const host = await AgentHost.start({
    executable: process.execPath,
    onStderr: (chunk) => diagnostics += chunk,
  });

  try {
    const append = (chunk) => output += chunk;
    host.subscribe(append);
    host.subscribe(() => { throw new Error('subscriber failure'); });
    const unsubscribe = host.subscribe(append);
    unsubscribe();
    await host.write('process.stdout.write("Frame ☀️ 🧩");\n');
    await host.write('process.stderr.write("diagnostic");\n');
    const disposed = host.dispose();
    assert.equal(host.dispose(), disposed);
    await disposed;
    assert.equal(await host.completion, 0);
    assert.equal(output, 'Frame ☀️ 🧩');
    assert.equal(diagnostics, 'diagnostic');
    await assert.rejects(host.write('late\n'), /closed/);
  } finally {
    await host.dispose();
  }
});

test('rejects when the executable fails to start', async () => {
  await assert.rejects(
    AgentHost.start({executable: join(tmpdir(), 'missing-frame-agent-server')}),
    {code: 'ENOENT'},
  );
});

test('forced shutdown closes output inherited by a descendant', {timeout: 25000}, async (context) => {
  context.mock.timers.enable({apis: ['setTimeout']});
  const host = await AgentHost.start({executable: process.execPath});
  const descendantStarted = new Promise((resolve) => {
    let output = '';
    host.subscribe((chunk) => {
      output += chunk;
      if (output.includes('descendant started')) resolve();
    });
  });

  try {
    await host.write(`
      const {spawn} = require('node:child_process');
      spawn(process.execPath, ['-e', 'setTimeout(() => {}, 40000)'], {stdio: 'inherit'});
      process.stdout.write('descendant started');
      setTimeout(() => {}, 40000);
    `);
    const disposed = host.dispose();
    await descendantStarted;
    context.mock.timers.tick(20000);
    await disposed;
    assert.notEqual(await host.completion, 0);
  } finally {
    await host.dispose();
  }
});
