// Check 4, in the pod: submit workflow `hello` to `workcell serve`, poll with a bounded wait,
// then read the event log (node's built-in sqlite module, read-only). Prints evidence lines and one
// `RESULT <PASS|FAIL> <sentence>` line, and `RUNID <id>` so later checks can find the session.
'use strict';
const fs = require('node:fs');
const { DatabaseSync } = require('node:sqlite');
const API = 'http://127.0.0.1:8080';
// ADR-0022: this script runs as the control-plane uid 1002 (run.sh drops to it), the owner of the
// database and of the capture dir; /work/hello.txt is removed beforehand by run.sh as uid 1000.
const DB = '/var/lib/wce2e/db/serve/workcell.db';
const OUT = '/work/hello.txt';
const CAPTURE_DIR = '/var/lib/wce2e/state/serve';
const WAIT_MS = Number(process.env.WCE2E_RUN_WAIT_S || 240) * 1000;
const runId = `e2e-${Date.now().toString(36)}`;
// opencode mode (WCE2E_MODE=opencode): the same run, executed by /usr/local/bin/opencode (from
// the image), which must be 2.x. The agentgateway log is counted around the run; check 5 reads
// the evidence file.
const OPENCODE = process.env.WCE2E_MODE === 'opencode';
const OC_BIN = '/usr/local/bin/opencode';
// `workcell serve` starts agentgateway and copies its output into its own log, each line prefixed
// "agentgateway: ". That log is 1002:1002 mode 0600; run.sh drops this script to uid 1002 so it can
// count lines.
const AGW_LOG = '/var/lib/wce2e/state/serve/workcell.log';
const EVIDENCE = `${CAPTURE_DIR}/c5-evidence-${runId}.txt`;

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

// Count log lines that mention a chat-completions request. Only the count leaves this function.
function chatLines() {
  try {
    return fs.readFileSync(AGW_LOG, 'utf8').split('\n').filter((l) => l.startsWith('agentgateway: ') && /chat\/completions/.test(l)).length;
  } catch { return -1; }
}

function opencodeVersion() {
  const home = `${CAPTURE_DIR}/oc-version-home`;
  try {
    fs.mkdirSync(home, { recursive: true });
    const out = require('node:child_process').execFileSync(OC_BIN, ['--version'], {
      encoding: 'utf8',
      timeout: 30000,
      env: { PATH: process.env.PATH, HOME: home, OPENCODE_DISABLE_AUTOUPDATE: '1', OPENCODE_DISABLE_MODELS_FETCH: '1' },
    });
    return out.trim().split('\n').pop().slice(0, 60);
  } catch (e) {
    return `unknown (${e.name})`;
  }
}

(async () => {
  let version = '';
  if (OPENCODE) {
    version = opencodeVersion();
    console.log(`${OC_BIN} --version: ${version}`);
  }
  const before = OPENCODE ? chatLines() : 0;
  try { fs.rmSync(OUT, { force: true }); } catch { /* none */ }
  console.log(`RUNID ${runId}`);
  // The environment holds the path of the API token file only; the token is never printed.
  const auth = { authorization: `Bearer ${fs.readFileSync(process.env.WCE2E_API_TOKEN_FILE, 'utf8').trim()}` };
  const post = await fetch(`${API}/v1/runs`, {
    method: 'POST',
    headers: { 'content-type': 'application/json', ...auth },
    body: JSON.stringify({ workflow: 'hello', run_id: runId }),
  });
  console.log(`POST /v1/runs: HTTP ${post.status}`);
  if (post.status !== 202) {
    console.log(`body: ${(await post.text()).slice(0, 200)}`);
    console.log('RESULT FAIL the control plane did not accept the run');
    return;
  }
  const t0 = Date.now();
  let state = 'unknown';
  let view = {};
  let captured = false;
  const live = `/var/lib/wce2e/sessions/runs/${runId}/coder/srt-settings.json`;
  while (Date.now() - t0 < WAIT_MS) {
    // The engine deletes the session directory when the run ends. Keep a copy of the srt settings
    // it wrote, so checks 2 and 3 can launch srt with the real file.
    if (!captured) {
      try {
        fs.copyFileSync(live, `${CAPTURE_DIR}/captured-srt-settings-${runId}.json`);
        // 0644: sandbox.sh (check 2, 3) reads it as other uids. It holds no secret.
        fs.chmodSync(`${CAPTURE_DIR}/captured-srt-settings-${runId}.json`, 0o644);
        captured = true;
      } catch { /* not written yet, or already gone */ }
    }
    const r = await fetch(`${API}/v1/runs/${runId}`, { headers: auth });
    if (r.status !== 200) {
      console.log(`GET /v1/runs/${runId}: HTTP ${r.status}`);
      console.log(`RESULT FAIL reading the run state gave HTTP ${r.status}, not 200`);
      return;
    }
    view = await r.json();
    state = view.state;
    if (state !== 'running') break;
    await sleep(150);
  }
  console.log(`engine srt settings captured during the run: ${captured ? 'yes' : 'no'}`);
  console.log(`run state after ${Math.round((Date.now() - t0) / 1000)} s: ${state}`);
  console.log(`steps: ${JSON.stringify(view.steps ?? []).slice(0, 300)}`);

  const db = new DatabaseSync(DB, { readOnly: true });
  const rows = db
    .prepare('SELECT seq, step_path, attempt, kind, payload FROM events WHERE run_id = ? ORDER BY seq')
    .all(runId);
  db.close();
  console.log(`event kinds in order: ${rows.map((r) => r.kind).join(' > ')}`);
  for (const r of rows) {
    if (r.kind === 'step_failed' || r.kind === 'run_failed') {
      console.log(`${r.kind} payload: ${String(r.payload).slice(0, 400)}`);
    }
  }
  const kinds = rows.map((r) => r.kind);
  const expected = ['run_started', 'step_started', 'session_started', 'prompt_sent',
    'permission_decided', 'turn_ended', 'step_completed', 'run_completed'];
  // The expected kinds must appear in this order; other events may sit in between.
  let at = 0;
  const missing = [];
  for (const k of expected) {
    const found = kinds.indexOf(k, at);
    if (found < 0) missing.push(k); else at = found + 1;
  }
  const orderOk = missing.length === 0;
  console.log(`expected event kinds in order: ${orderOk ? 'yes' : `no, first one missing or out of order: ${missing[0]}`}`);
  const fileOk = fs.existsSync(OUT);
  const bytes = fileOk ? fs.statSync(OUT).size : 0;
  console.log(`${OUT} exists: ${fileOk ? 'yes' : 'no'}, ${bytes} bytes`);
  if (fileOk) console.log(`${OUT} content: ${JSON.stringify(fs.readFileSync(OUT, 'utf8').slice(0, 80))}`);
  const oc2 = !OPENCODE || /^\D*2\.\d+/.test(version);
  if (OPENCODE) {
    const after = chatLines();
    const delta = before >= 0 && after >= 0 ? after - before : -1;
    console.log(`agentgateway log lines mentioning chat/completions during the run: ${delta < 0 ? 'log not readable' : delta}`);
    try {
      fs.writeFileSync(EVIDENCE, `version=${version}\noc2=${oc2 ? 'yes' : 'no'}\nstate=${state}\nchat_lines=${delta}\n`);
    } catch { /* check 5 then has no evidence */ }
  }
  if (!oc2) {
    console.log(`RESULT FAIL ${OC_BIN} reports "${version}", which is not 2.x; Workcell supports only opencode 2.x`);
  } else if (state === 'completed' && orderOk && fileOk && bytes > 0) {
    const who = OPENCODE ? `opencode ${version}` : 'Claude Code';
    console.log(`RESULT PASS ${who} wrote a non-empty hello.txt through the engine; run completed and the eight expected events appear in order`);
  } else {
    console.log(`RESULT FAIL run state=${state}, events in order=${orderOk}${orderOk ? '' : ` (missing or out of order: ${missing.join(', ')})`}, hello.txt exists=${fileOk}, bytes=${bytes}`);
  }
})().catch((e) => {
  console.log(`error: ${e.name}: ${e.message}`);
  console.log('RESULT FAIL the check itself failed to run');
});
