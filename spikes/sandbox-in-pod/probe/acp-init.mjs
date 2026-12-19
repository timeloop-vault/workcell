// Minimal stdio ACP client for the probe: spawn the given command, send one JSON-RPC
// `initialize` request, wait for the result, close stdin, make sure the child is gone.
// Usage: node acp-init.mjs <command> [args...]
// Prints one line of detail. Exit 0 = well-formed initialize result, 1 = anything else.
// No dependencies, no credential, no model call.
import { spawn } from 'node:child_process';

const TIMEOUT_MS = 30000;
const GRACE_MS = 3000;
const argv = process.argv.slice(2);
if (argv.length === 0) {
  console.log('usage: acp-init.mjs <command> [args...]');
  process.exit(1);
}

let done = false;
let lastErr = '';
let buf = '';
const child = spawn(argv[0], argv.slice(1), { stdio: ['pipe', 'pipe', 'pipe'] });

function oneLine(s) {
  return String(s).replace(/\s+/g, ' ').trim().slice(0, 160);
}

// Stop the child we started (only that PID), then report and exit.
function finish(ok, detail) {
  if (done) return;
  done = true;
  clearTimeout(timer);
  const report = () => {
    console.log(oneLine(detail));
    process.exit(ok ? 0 : 1);
  };
  if (child.exitCode !== null || child.signalCode !== null) return report();
  // Only the direct child is signalled (SIGTERM, then SIGKILL). Helpers it forked are not
  // tracked; they are expected to exit when their stdin closes or when the pod is deleted.
  child.once('close', () => {
    clearTimeout(killer);
    report();
  });
  const killer = setTimeout(() => {
    child.kill('SIGKILL');
    setTimeout(report, 1000);
  }, GRACE_MS);
  try {
    child.stdin.end();
  } catch {
    // stdin already closed
  }
  setTimeout(() => child.kill('SIGTERM'), GRACE_MS / 2);
}

const timer = setTimeout(
  () => finish(false, `timeout after ${TIMEOUT_MS / 1000} s without initialize result ${lastErr}`),
  TIMEOUT_MS,
);

child.on('error', (e) => finish(false, `spawn failed: ${e.message}`));
child.on('exit', (code, sig) => {
  if (!done) finish(false, `child exited early code=${code} signal=${sig} ${lastErr}`);
});
child.stderr.on('data', (d) => {
  const lines = String(d).split('\n').filter((l) => l.trim() !== '');
  if (lines.length > 0) lastErr = `stderr: ${lines[lines.length - 1]}`;
});
child.stdout.on('data', (d) => {
  buf += d;
  let i;
  while ((i = buf.indexOf('\n')) >= 0) {
    const line = buf.slice(0, i).trim();
    buf = buf.slice(i + 1);
    if (line === '') continue;
    let msg;
    try {
      msg = JSON.parse(line);
    } catch {
      continue; // not JSON: ignore, the adapter may log to stdout
    }
    if (msg.id !== 1) continue;
    if (msg.error) return finish(false, `initialize error: ${JSON.stringify(msg.error)}`);
    const r = msg.result;
    if (r && typeof r === 'object' && typeof r.protocolVersion === 'number') {
      const name = r.agentInfo && r.agentInfo.name ? r.agentInfo.name : 'unknown';
      return finish(true, `initialize ok protocolVersion=${r.protocolVersion} agent=${name}`);
    }
    return finish(false, `malformed initialize result: ${JSON.stringify(msg).slice(0, 120)}`);
  }
});

const request = {
  jsonrpc: '2.0',
  id: 1,
  method: 'initialize',
  params: {
    protocolVersion: 1,
    clientCapabilities: {},
    clientInfo: { name: 'workcell-probe', version: '0' },
  },
};
child.stdin.on('error', () => {});
child.stdin.write(`${JSON.stringify(request)}\n`);
