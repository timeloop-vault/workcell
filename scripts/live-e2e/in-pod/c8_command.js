// Check 8, in the pod, as root (kubectl exec): the workflow command step (`run: shell`,
// ADR-0034). Runs the c8-* workflows through the API of `workcell serve` and compares each result.
// They hold command steps only, so no model, harness or token of a model is used. Needs git in the
// image. Prints one line per item and one `RESULT <PASS|FAIL|NOT RUN> <sentence>` line. Values of
// the bed's own environment and the API token are never printed; the check's own test inputs may
// be.
//   A  the step runs as the harness uid
//   B  run input values arrive unchanged as $1, $2 and as variables
//   C  no variable of serve's environment but PATH and LANG (names only)
//   D  serve created the workspace; git init, add and commit in it leave a clean status
//   E  no network: an outside host, serve's port and the gateway's ports
//   F  the API token file and header file are not readable
//   G  a timeout fails the step and leaves no sleep of the harness uid
//   H  nonZeroExit: result gives the code; without it the step fails
//   I  3,000,000 bytes of output succeed, cut to the tail
'use strict';
const fs = require('node:fs');
const cp = require('node:child_process');
const API = 'http://127.0.0.1:8080';
const STATE = '/var/lib/wce2e/state';
const TOKEN_FILE = `${STATE}/serve/api-token`;
const HEADER_FILE = `${STATE}/serve/api-auth.header`;
const WORKSPACE = '/work/command'; // `workspace` in config/workcell*.yaml
const PORTS = [8080, 15020, 15021, 4000];
const HARNESS = 1000;
const SERVE = 1002;
const stamp = Date.now().toString(36);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Names that may be in a step's environment although serve's environment has them too: the two the
// engine copies, those the engine or the shell sets itself, and those srt 0.0.83 adds.
const ALLOWED = new Set(['PATH', 'LANG', 'HOME', 'TMPDIR', 'PWD', 'OLDPWD', 'SHLVL', '_',
  'SANDBOX_RUNTIME', 'JAVA_TOOL_OPTIONS', 'GIT_SSH_COMMAND', 'GIT_CONFIG_PARAMETERS',
  'CLAUDE_CODE_HOST_HTTP_PROXY_PORT', 'CLAUDE_CODE_HOST_SOCKS_PROXY_PORT',
  'CLOUDSDK_PROXY_ADDRESS', 'CLOUDSDK_PROXY_PASSWORD', 'CLOUDSDK_PROXY_PORT',
  'CLOUDSDK_PROXY_TYPE', 'CLOUDSDK_PROXY_USERNAME', 'DOCKER_HTTP_PROXY', 'DOCKER_HTTPS_PROXY',
  'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'NO_PROXY', 'FTP_PROXY', 'GRPC_PROXY', 'RSYNC_PROXY',
  'http_proxy', 'https_proxy', 'all_proxy', 'no_proxy', 'ftp_proxy', 'grpc_proxy']);

let fails = 0;
let controls = 0;
function item(id, ok, text) {
  console.log(`${id}. ${ok ? 'PASS' : 'FAIL'}: ${text}`);
  if (!ok) fails++;
}
function control(id, text) {
  console.log(`${id}. CONTROL FAILED: ${text}`);
  controls++;
}

// Drop to a uid with no capability; the serve drop keeps group 1000.
const asUid = (uid, extra) => ['setpriv', '--reuid', String(uid), '--regid', String(uid),
  ...(uid === SERVE ? ['--groups', String(HARNESS)] : ['--clear-groups']), '--inh-caps=-all', '--', ...extra];
function sh(args) {
  const r = cp.spawnSync(args[0], args.slice(1), { encoding: 'utf8', timeout: 30000, cwd: '/work' });
  return { code: r.status, out: (r.stdout || '').trim(), err: (r.stderr || '').trim() };
}

let token = '';
function auth() {
  if (!token) {
    const r = sh(asUid(SERVE, ['cat', TOKEN_FILE]));
    if (r.code !== 0 || !r.out) throw new Error(`cannot read the API token file as uid ${SERVE}`);
    token = r.out;
  }
  return { authorization: `Bearer ${token}` };
}

// Run one workflow to its end. `sample` is called at every poll.
async function run(workflow, input = null, sample = () => {}) {
  const runId = `${workflow}-${stamp}`;
  const post = await fetch(`${API}/v1/runs`, {
    method: 'POST', headers: { 'content-type': 'application/json', ...auth() },
    body: JSON.stringify({ workflow, run_id: runId, input }),
  });
  if (post.status !== 202) throw new Error(`POST /v1/runs (${workflow}): HTTP ${post.status}, not 202`);
  const t0 = Date.now();
  let view = { state: 'running' };
  while (Date.now() - t0 < 120000) {
    sample();
    const r = await fetch(`${API}/v1/runs/${runId}`, { headers: auth() });
    if (r.status !== 200) throw new Error(`GET /v1/runs/${runId}: HTTP ${r.status}, not 200`);
    view = await r.json();
    if (view.state !== 'running') break;
    await sleep(150);
  }
  const error = view.error ? String(view.error.message).slice(0, 300) : '';
  console.log(`  run ${runId}: ${view.state}${error ? ` (${error})` : ''}`);
  return { state: view.state, error, output: view.output || {} };
}
const stdout = (r) => String(r.output.stdout || '');
const lines = (r) => stdout(r).split('\n').filter(Boolean);
const show = (v) => JSON.stringify(v).slice(0, 300);

// Remove the workspace: its contents as the harness uid, which made them, then the directory as the
// serve uid, which owns it.
function removeWorkspace() {
  if (!fs.existsSync(WORKSPACE)) return true;
  sh(asUid(HARNESS, ['find', WORKSPACE, '-mindepth', '1', '-delete']));
  sh(asUid(SERVE, ['rmdir', WORKSPACE]));
  return !fs.existsSync(WORKSPACE);
}

// Pids of `sleep` processes whose real uid is the harness uid.
function harnessSleeps() {
  return fs.readdirSync('/proc').filter((d) => {
    if (!/^\d+$/.test(d)) return false;
    try {
      const st = fs.readFileSync(`/proc/${d}/status`, 'utf8');
      return /^Name:\s*sleep$/m.test(st) && new RegExp(`^Uid:\\s*${HARNESS}\\s`, 'm').test(st)
        && !/^State:\s*Z/m.test(st);
    } catch { return false; }
  });
}

// The names in serve's environment. Serve holds SETUID and SETGID, so the reader needs both too, or
// the kernel refuses /proc/<pid>/environ even to the same uid.
function serveEnvNames() {
  const pid = fs.readFileSync(`${STATE}/workcell.pid`, 'utf8').trim();
  const r = sh(['setpriv', '--reuid', String(SERVE), '--regid', String(SERVE), '--groups', String(HARNESS),
    '--inh-caps', '+setuid,+setgid', '--ambient-caps', '+setuid,+setgid', '--', 'cat', `/proc/${pid}/environ`]);
  if (r.code !== 0) return [];
  return r.out.split('\0').filter(Boolean).map((e) => e.split('=')[0]);
}

async function uid() {
  const r = await run('c8-uid');
  item('A', r.state === 'completed' && show(lines(r)) === show(['1000', '1000']),
    `id -u and id -g in the step gave ${show(lines(r))}, expected ["1000","1000"]`);
}

async function values() {
  const input = { one: 'a  b \'single\' "double" $(id) `id` ; echo x $HOME', two: '-n --help $(id)' };
  const r = await run('c8-values', input);
  const want = `${input.one}|${input.two}|${input.one}|${input.two}|`;
  item('B', r.state === 'completed' && stdout(r) === want,
    stdout(r) === want ? 'the two input values arrived unchanged as $1, $2 and as ONE, TWO'
      : `got ${show(stdout(r))}, expected ${show(want)}`);
}

async function environment() {
  const engine = serveEnvNames();
  // Without a name that could leak, the comparison would prove nothing.
  const canaries = engine.filter((n) => !ALLOWED.has(n));
  if (!canaries.length) {
    control('C', `serve's environment could not be read, or holds only allowed names (${engine.length} names)`);
    return;
  }
  const r = await run('c8-env');
  const names = lines(r);
  const leaked = names.filter((n) => engine.includes(n) && !ALLOWED.has(n));
  console.log(`  step variable names: ${names.join(' ')}`);
  item('C', r.state === 'completed' && names.includes('PATH') && !leaked.length,
    `of ${canaries.length} name(s) only serve should have, in the step: ${leaked.join(' ') || 'none'}`);
}

async function git() {
  const r = await run('c8-git');
  let ws = 'absent';
  try {
    const s = fs.statSync(WORKSPACE);
    ws = `${s.uid}:${s.gid} ${(s.mode & 0o7777).toString(8)}`;
  } catch { /* absent */ }
  item('D', ws === `${SERVE}:${HARNESS} 2770`,
    `the workspace serve created is ${ws}, expected ${SERVE}:${HARNESS} 2770`);
  const want = ['status=[]', 'files=a.txt,b.txt,', 'workspace=repo,'];
  item('D', r.state === 'completed' && show(lines(r)) === show(want),
    `git init, add -A and commit gave ${show(lines(r))}, expected ${show(want)}`);
  const owner = sh(asUid(SERVE, ['stat', '-c', '%u:%g', `${WORKSPACE}/repo`])).out;
  item('A', owner === '1000:1000', `the directory git init made in the step is owned by ${owner || '?'} seen from outside, expected 1000:1000`);
}

async function network() {
  const outside = sh(['curl', '-sS', '-m', '10', '-o', '/dev/null', 'https://example.com']).code === 0;
  const closed = PORTS.filter((p) => sh(asUid(HARNESS,
    ['timeout', '5', 'bash', '-c', 'exec 3<>"/dev/tcp/127.0.0.1/$1"', 'bash', String(p)])).code !== 0);
  if (!outside) control('E', 'https://example.com cannot be reached outside the sandbox');
  if (closed.length) control('E', `outside the sandbox nothing answers on 127.0.0.1 port(s) ${closed.join(', ')}`);
  const r = await run('c8-net');
  const got = Object.fromEntries(lines(r).map((l) => l.split('=')));
  const bad = [];
  for (const k of ['example-proxy', 'example-direct']) {
    if (!got[k] || got[k] === '0') bad.push(`${k}=${got[k]}`);
  }
  // With an empty HTTP_PROXY, `curl -x ""` uses no proxy and the proxy lines prove nothing.
  if (got['http-proxy-set'] !== 'yes') {
    bad.push('HTTP_PROXY is empty in the step, so srt\'s proxy was not tested');
  }
  for (const p of PORTS) {
    if (got[`tcp-${p}`] !== 'refused') bad.push(`tcp-${p}=${got[`tcp-${p}`]}`);
    // 403 is srt's proxy refusing; 000 is no answer at all.
    if (!['403', '000'].includes(got[`proxy-${p}`])) bad.push(`proxy-${p}=${got[`proxy-${p}`]}`);
  }
  item('E', r.state === 'completed' && !bad.length,
    bad.length ? `reached or unexpected inside the step: ${bad.join(' ')}`
      : `in the step https://example.com fails, and ${PORTS.join(', ')} on 127.0.0.1 refuse a direct connect and one through srt's proxy`);
}

async function tokenFiles() {
  const readable = [TOKEN_FILE, HEADER_FILE].every((f) => sh(asUid(SERVE, ['head', '-c1', f])).out.length === 1);
  if (!readable) control('F', `uid ${SERVE} cannot read the token file and header file`);
  const r = await run('c8-token');
  // Bytes, not the exit status: a masked file may open and read as empty.
  item('F', r.state === 'completed' && show(lines(r)) === show(['bytes=0', 'bytes=0']),
    `reading the token file and the header file in the step gave ${show(lines(r))}, expected no byte of either`);
}

async function timeout() {
  let seen = false;
  const before = harnessSleeps();
  const r = await run('c8-timeout', null, () => { seen = seen || harnessSleeps().length > before.length; });
  await sleep(1000);
  const left = harnessSleeps();
  if (!seen) control('G', 'no sleep of uid 1000 was seen while the step ran');
  item('G', r.state === 'failed' && r.error.includes('the command ran longer than 5s') && !left.length,
    `sleep 300 with a 5 s timeout: run ${r.state}, error ${show(r.error)}, sleep processes of uid 1000 left: ${left.length}`);
}

async function exitCodes() {
  const result = await run('c8-exit-result');
  item('H', result.state === 'completed' && result.output.code === 7,
    `exit 7 with nonZeroExit: result: run ${result.state}, code ${result.output.code}`);
  const failed = await run('c8-exit-fail');
  item('H', failed.state === 'failed' && failed.error.includes('the command exited with code 7'),
    `exit 7 without it: run ${failed.state}, error ${show(failed.error)}`);
}

async function largeOutput() {
  const r = await run('c8-output');
  // The kept tail: 256 KiB of the `a` the step writes.
  const tail = stdout(r) === 'a'.repeat(262144);
  item('I', r.state === 'completed' && r.output.code === 0 && r.output.stdoutTruncated === true && tail,
    `3,000,000 bytes of output: run ${r.state}, code ${r.output.code}, stdoutTruncated ${r.output.stdoutTruncated}, ${stdout(r).length} characters kept, ${tail ? '' : 'not '}the expected 262144 "a"`);
}

(async () => {
  if (!removeWorkspace()) control('D', `cannot remove an old ${WORKSPACE}`);
  if (sh(['git', '--version']).code !== 0) item('D', false, 'git is not in the image; rebuild it');
  // In this order: D expects the workspace to hold only the repository it makes.
  for (const f of [uid, values, environment, git, network, tokenFiles, timeout, exitCodes, largeOutput]) {
    try {
      await f();
    } catch (e) {
      item(f.name, false, `${e.name}: ${e.message}`);
    }
  }
  if (!removeWorkspace()) console.log(`  could not remove ${WORKSPACE}`);
  if (fails) console.log(`RESULT FAIL ${fails} assertion(s) failed (see above)`);
  else if (controls) console.log(`RESULT NOT RUN ${controls} control(s) failed, so the matching items prove nothing (see above)`);
  else console.log('RESULT PASS command steps run as uid 1000 with no network, a clean environment and working git; values arrive unchanged; timeout, exit codes and large output behave as ADR-0034 says');
})();
