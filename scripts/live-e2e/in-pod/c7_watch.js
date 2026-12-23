// Check 7, items E, F and G, in the pod, as root (kubectl exec). Starts a run through the API and
// watches /proc while it runs. Prints evidence lines and tagged result lines; c7_uids.sh turns them
// into the check's verdict. Never prints a command line, an environment or a token: only process
// names, uids, gids and capability masks.
//   node c7_watch.js watch <workflow>        E and F: a run to its end, sampled all along
//   node c7_watch.js forced-stop <workflow>  G: stop `workcell serve` while a harness runs
'use strict';
const fs = require('node:fs');
const cp = require('node:child_process');
const API = 'http://127.0.0.1:8080';
const RUNS = '/var/lib/wce2e/sessions/runs';
const STATE = '/var/lib/wce2e/state';
const HARNESS = 1000;
const GATEWAY = 1001;
const SERVE = 1002;
// The harness process of the run by its comm name (WCE2E_MODE comes from run.sh through c7_uids.sh).
const HARNESS_RE = process.env.WCE2E_MODE === 'opencode' ? /^opencode/ : /^claude/;
// H (file descriptors the harness must not inherit): any target under these, serve's listening
// socket and any log are a failure. With H_STRICT every fd above 2 must also be a pipe, socket or
// anonymous inode, a file under the run's session directory, or a character device such as
// /dev/null.
const H_STRICT = true;
const SERVE_PORT_HEX = '1F90'; // 8080
const mode = process.argv[2];
const workflow = process.argv[3] || 'hello';
const runId = `c7-${Date.now().toString(36)}`;
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const nowS = (t0) => ((Date.now() - t0) / 1000).toFixed(1);

// Drop to a uid like the engine does (no capability); the serve drop keeps group 1000.
const asUid = (uid, extra) => ['setpriv', '--reuid', String(uid), '--regid', String(uid),
  ...(uid === SERVE ? ['--groups', String(HARNESS)] : ['--clear-groups']), '--inh-caps=-all', '--', ...extra];

// State and start time (fields 3 and 22) of /proc/<pid>/stat. comm (field 2) may hold spaces and
// parentheses, so the fields are counted from after the last ')'.
function parseStat(raw) {
  const f = raw.slice(raw.lastIndexOf(')') + 1).trim().split(/\s+/);
  return { state: f[0], start: f[19] };
}
// A pid is the same process as the recorded one only with the same start time (else it was reused).
const sameProcess = (recorded, start) => recorded !== undefined && recorded === start;
function readProc(pid) {
  try {
    const st = fs.readFileSync(`/proc/${pid}/status`, 'utf8');
    const f = (k) => (st.match(new RegExp(`^${k}:\\s*(.*)$`, 'm')) || [, ''])[1].trim();
    let cmd = '';
    try { cmd = fs.readFileSync(`/proc/${pid}/cmdline`, 'utf8').replace(/\0/g, ' '); } catch { /* gone */ }
    const { start } = parseStat(fs.readFileSync(`/proc/${pid}/stat`, 'utf8'));
    return {
      start, pid: Number(pid), name: f('Name'), state: f('State')[0] || '?', ppid: Number(f('PPid')),
      uid: f('Uid').split(/\s+/).map(Number), gid: f('Gid').split(/\s+/).map(Number),
      inh: f('CapInh'), prm: f('CapPrm'), eff: f('CapEff'), amb: f('CapAmb'), cmd,
    };
  } catch { return null; }
}
function scan() {
  const out = [];
  for (const d of fs.readdirSync('/proc')) {
    if (!/^\d+$/.test(d)) continue;
    const p = readProc(d);
    if (p) out.push(p);
  }
  return out;
}
// Every uid-1000 process (real uid) that is there now and is not one of `before` (pid -> start
// time), zombies left out; and what could not be read. A process that exited meanwhile (ENOENT,
// ESRCH) is neither.
function rescanHarness(before) {
  const survivors = [];
  const unread = [];
  let dirs;
  try { dirs = fs.readdirSync('/proc'); } catch (e) { return { survivors, unread: [`/proc (${e.code})`] }; }
  for (const d of dirs) {
    if (!/^\d+$/.test(d)) continue;
    try {
      const st = fs.readFileSync(`/proc/${d}/status`, 'utf8');
      const uid = (st.match(/^Uid:\s*(\d+)/m) || [])[1];
      if (uid === undefined) { unread.push(`pid ${d} (no Uid line)`); continue; }
      if (Number(uid) !== HARNESS) continue;
      const s = parseStat(fs.readFileSync(`/proc/${d}/stat`, 'utf8'));
      if (s.state === 'Z' || s.state === 'X' || sameProcess(before.get(Number(d)), s.start)) continue;
      survivors.push({ pid: Number(d), name: (st.match(/^Name:\s*(.*)$/m) || [, '?'])[1] });
    } catch (e) {
      if (e.code !== 'ENOENT' && e.code !== 'ESRCH') unread.push(`pid ${d} (${e.code})`);
    }
  }
  return { survivors, unread };
}
// pids that descend from `root` (inclusive).
function descendants(procs, root) {
  const kids = new Map();
  for (const p of procs) {
    if (!kids.has(p.ppid)) kids.set(p.ppid, []);
    kids.get(p.ppid).push(p.pid);
  }
  const seen = new Set([root]);
  const todo = [root];
  while (todo.length) for (const k of kids.get(todo.pop()) || []) if (!seen.has(k)) { seen.add(k); todo.push(k); }
  return seen;
}
// The processes of this run: those whose command line names the run's session directory (never the
// setpriv launcher, which is still uid 1002 for a moment) and everything below them. Our own helper
// processes (`find` as 1002) are left out.
function runTree(procs) {
  const mine = descendants(procs, process.pid);
  const roots = procs.filter((p) => !mine.has(p.pid) && p.name !== 'setpriv' && p.cmd.includes(`/runs/${runId}/`));
  const keep = new Set();
  for (const r of roots) for (const k of descendants(procs, r.pid)) keep.add(k);
  return procs.filter((p) => keep.has(p.pid) && !mine.has(p.pid) && p.state !== 'Z');
}
const zero = (m) => /^0+$/.test(m);
const fmt = (p) => `pid ${p.pid} ${p.name} uid=${p.uid.join('/')} gid=${p.gid.join('/')} CapInh=${p.inh} CapPrm=${p.prm} CapEff=${p.eff} CapAmb=${p.amb}`;

// A process holds capabilities when any of its four sets is not zero (CapInh counts).
const hasCaps = (p) => !zero(p.inh) || !zero(p.prm) || !zero(p.eff) || !zero(p.amb);
// A process's capabilities apply to the user namespace it is in. They are harmless here when that
// namespace maps NOTHING but the harness id of the enclosing namespace: such a process can never
// act as another uid or gid of the pod or container, whatever it holds inside. Read from outside,
// the map is then exactly one line whose second field (the id in the reader's namespace) is the
// harness id and whose third field (the length) is 1. The first field (the id inside the
// namespace) does not matter: "1000 1000 1" (srt's apply-seccomp helpers) and "0 1000 1" (bwrap's
// intermediate namespace) both own only id 1000. Used for uid_map and for gid_map alike.
// The reader is this script (the check, root in the pod's or container's own user namespace), so
// "the reader's namespace" is that one. A map equal to the reader's own (identity, many ids), a
// multi-line map, a length above 1, another outer id, or an empty (unreadable) map is rejected.
function mapIsHarnessOnly(raw) {
  const lines = String(raw || '').split('\n').map((s) => s.trim()).filter(Boolean);
  if (lines.length !== 1) return false;
  const f = lines[0].split(/\s+/);
  if (f.length !== 3 || !f.every((x) => /^\d+$/.test(x))) return false;
  return Number(f[1]) === HARNESS && Number(f[2]) === 1;
}
const nsIsHarnessOnly = (p) => mapIsHarnessOnly(p.nsRaw) && mapIsHarnessOnly(p.gnsRaw);
if (process.env.C7_WATCH_SELFTEST) {
  for (const m of ['1000 1000 1', '0 1000 1', '0 0 4294967295', '0 1000 2', '0 1001 1', '0 1000 1\n1 2000 1', '']) {
    console.log(`${JSON.stringify(m).padEnd(24)} ${mapIsHarnessOnly(m) ? 'accept' : 'reject'}`);
  }
  process.exit(0);
}
// Socket inodes that listen on serve's port.
function serveListenInodes() {
  const out = new Set();
  for (const f of ['/proc/net/tcp', '/proc/net/tcp6']) {
    for (const l of cat(f).split('\n').slice(1)) {
      const c = l.trim().split(/\s+/);
      if (c.length > 9 && c[3] === '0A' && c[1].split(':')[1] === SERVE_PORT_HEX) out.add(c[9]);
    }
  }
  return out;
}
// The fd table of a pid, read as uid 1000 (root has no capability over another uid's /proc/<pid>/fd).
// Null when it could not be listed. Only the fd numbers and what they point at are returned.
function listFds(pid) {
  const r = sh(asUid(HARNESS, ['sh', '-c',
    'for f in /proc/$1/fd/*; do [ -e "$f" ] || [ -L "$f" ] || continue; printf "%s %s\\n" "${f##*/}" "$(readlink "$f")"; done', 'sh', String(pid)]));
  if (r.code !== 0 || !r.out) return null;
  const fds = [];
  for (const l of r.out.split('\n')) {
    const m = l.match(/^(\d+) (.*)$/);
    if (m && m[2]) fds.push({ fd: Number(m[1]), target: m[2].replace(/ \(deleted\)$/, "") }); // an empty target: readlink was refused
  }
  return fds.length ? fds : null;
}

// An answer of the API (or a missing token) that fails the items, as opposed to "not observed".
class ApiError extends Error {}
// The API token file is 0600 and owned by the serve uid, so root cannot read it: `cat` it as that
// uid. The token reaches this process through a pipe only and is never printed. The environment
// holds the path only.
let token = '';
function auth() {
  if (!token) {
    const file = process.env.WCE2E_API_TOKEN_FILE;
    const r = file ? sh(asUid(SERVE, ['cat', file])) : null;
    if (!r || r.code !== 0 || !r.out) throw new ApiError(`cannot read the API token file as uid ${SERVE} (WCE2E_API_TOKEN_FILE)`);
    token = r.out;
  }
  return { authorization: `Bearer ${token}` };
}
async function post() {
  const r = await fetch(`${API}/v1/runs`, {
    method: 'POST', headers: { 'content-type': 'application/json', ...auth() },
    body: JSON.stringify({ workflow, run_id: runId }),
  });
  console.log(`POST /v1/runs (${workflow}, ${runId}): HTTP ${r.status}`);
  if (r.status === 202) return;
  // Only the error `code` field of the body is read; the body itself is never printed.
  let code = '';
  try { code = (await r.json()).error.code; } catch { /* no JSON error body */ }
  throw new ApiError(`POST /v1/runs: HTTP ${r.status}, not 202${code ? ` (${code})` : ''}`);
}
async function runState() {
  const headers = auth();
  let status;
  try {
    const r = await fetch(`${API}/v1/runs/${runId}`, { headers });
    status = r.status;
    if (status === 200) return (await r.json()).state;
  } catch { return 'unreachable'; }
  throw new ApiError(`GET /v1/runs/${runId}: HTTP ${status}, not 200`);
}
function cat(f) { try { return fs.readFileSync(f, 'utf8').trim(); } catch { return ''; } }
function sh(args, opts = {}) {
  const r = cp.spawnSync(args[0], args.slice(1), { encoding: 'utf8', timeout: 60000, ...opts });
  return { code: r.status, out: (r.stdout || '').trim(), err: (r.stderr || '').trim() };
}

// ---- E and F ----
async function watch() {
  const servePid = Number(cat(`${STATE}/workcell.pid`));
  await post();
  const t0 = Date.now();
  const tree = new Map(); // pid -> first observation
  const odd = new Map(); // 1001 and 1002 processes that should not exist
  const entries = new Map(); // F: path -> "owner:group mode type"
  const denied = new Set();
  let lastFind = 0;
  let captured = false;
  let state = 'running';
  let lastState = 0;
  const serveSockets = serveListenInodes();
  const fdSeen = new Map(); // "pid fd target" -> { pid, comm, fd, target }
  const fdWho = new Map(); // pid -> comm of the processes whose fd table was read
  let fdSamples = 0;
  let fdUnreadable = 0;
  const harnessDenied = new Set(); // harness pids whose fd targets uid 1000 could not read
  let lastFd = 0;
  while (Date.now() - t0 < 300000) {
    const procs = scan();
    const mine = descendants(procs, process.pid);
    const rt = runTree(procs);
    for (const p of rt) {
      let q = tree.get(p.pid);
      if (!q) {
        q = p;
        q.names = new Set();
        // A process with capabilities may hold them only inside a user namespace that maps nothing
        // but the harness id (see mapIsHarnessOnly). uid_map and gid_map are read here, by this
        // script, in the pod's (container's) own user namespace, so the outer ids are relative to it.
        // The raw text is kept: the rule compares numbers.
        if (hasCaps(p)) {
          for (const [k, file] of [['nsRaw', 'uid_map'], ['gnsRaw', 'gid_map']]) {
            try { p[k] = fs.readFileSync(`/proc/${p.pid}/${file}`, 'utf8').trim(); } catch { p[k] = ''; }
          }
          p.ns = p.nsRaw.replace(/\s+/g, ' ');
          p.gns = p.gnsRaw.replace(/\s+/g, ' ');
        }
        tree.set(p.pid, q);
      }
      q.names.add(p.name); // a process can change its name by exec (a launcher into the harness)
    }
    // H: the fd table of the run's srt process (the child of serve's launch) and of the harness,
    // while the harness is alive.
    const harness = rt.find((p) => HARNESS_RE.test(p.name));
    if (harness && fdSamples < 8 && Date.now() - lastFd > 500) {
      lastFd = Date.now();
      const srt = rt.find((p) => p.ppid === servePid && p.uid[0] === HARNESS);
      let any = false;
      for (const [p, role] of [[srt, 'srt'], [harness, 'harness']]) {
        if (!p) continue;
        const fds = listFds(p.pid);
        if (!fds) { if (role === 'srt') fdUnreadable++; else harnessDenied.add(p.pid); continue; }
        if (role === 'srt') any = true;
        fdWho.set(p.pid, `${role} ${p.name}`);
        for (const f of fds) fdSeen.set(`${p.pid} ${f.fd} ${f.target}`, { pid: p.pid, comm: p.name, role, ...f });
      }
      if (any) fdSamples++;
    }
    for (const p of procs) {
      if (mine.has(p.pid)) continue;
      if (p.uid[0] === GATEWAY && p.name !== 'agentgateway') odd.set(p.pid, p);
      // serve's own short-lived helpers (setpriv, find, kill, sh before they drop or exec) are
      // children of the serve pid: serve's own, not strangers. Anything else as 1002 is flagged.
      if (p.uid[0] === SERVE && p.name !== 'workcell' && p.ppid !== servePid) odd.set(p.pid, p);
    }
    if (Date.now() - lastFind > 700 && fs.existsSync(`${RUNS}/${runId}`)) {
      lastFind = Date.now();
      // Keep a copy of the settings the engine wrote (item D launches srt with them): the session
      // directory is gone after the run. Done as uid 1002, which owns the directory.
      if (!captured) {
        const c = sh(asUid(SERVE, ['sh', '-c', 'cp "$1" "$2" && chmod 644 "$2"', 'sh',
          `${RUNS}/${runId}/coder/srt-settings.json`, '/var/lib/wce2e/probe/c7-engine-settings.json']));
        captured = c.code === 0;
      }
      const f = sh(asUid(SERVE, ['find', `${RUNS}/${runId}`, '-printf', '%U:%G %m %y %p\\n']));
      for (const l of f.out.split('\n')) {
        const m = l.match(/^(\S+) (\d+) (\S) (.*)$/);
        if (m) entries.set(m[4], `${m[1]} ${m[2]} ${m[3]}`);
      }
      for (const l of f.err.split('\n')) if (/Permission denied/.test(l)) denied.add(l.replace(/^.*?: /, '').replace(/'/g, '').split(':')[0]);
    }
    if (Date.now() - lastState > 500) {
      lastState = Date.now();
      state = await runState();
      if (state !== 'running') break;
    }
    await sleep(60);
  }
  console.log(`run ${runId}: state ${state} after ${nowS(t0)} s; engine srt settings copied: ${captured ? 'yes' : 'no'}`);

  // E
  const list = [...tree.values()];
  console.log(`E processes of the run observed: ${list.length}`);
  for (const p of list.slice(0, 40)) console.log(`E ${fmt(p)}${p.names.size > 1 ? ` (also named: ${[...p.names].filter((n) => n !== p.name).join(', ')})` : ''}`);
  const odd2 = [...odd.values()];
  for (const p of odd2.slice(0, 10)) console.log(`E unexpected process: ${fmt(p)} ppid ${p.ppid}`);
  const named = (re) => list.some((p) => [...p.names].some((n) => re.test(n)));
  const harnessSeen = named(HARNESS_RE);
  const bwrapSeen = named(/^bwrap/);
  const missing = [];
  if (list.length === 0) missing.push('no process of the run');
  if (!harnessSeen) missing.push(`no ${HARNESS_RE.source.replace('^', '')} (harness) process`);
  if (!bwrapSeen) missing.push('no bwrap process');
  if (missing.length) {
    console.log(`E_RESULT NOT_OBSERVED the samples caught ${missing.join(' and ')} (run state ${state}; the run was too short or the processes were not visible)`);
  } else {
    const badId = list.filter((p) => !p.uid.every((u) => u === HARNESS) || !p.gid.every((g) => g === HARNESS));
    const withCap = list.filter(hasCaps);
    const podNs = fs.readFileSync('/proc/self/uid_map', 'utf8').trim().replace(/\s+/g, ' ');
    // Accepted: capabilities only inside a user namespace whose uid_map and gid_map are each one
    // line mapping a single id (length 1) from the harness id of this namespace.
    const nested = withCap.filter(nsIsHarnessOnly);
    const badCap = withCap.filter((p) => !nsIsHarnessOnly(p));
    for (const p of withCap) console.log(`E capability holder: pid ${p.pid} ${p.name} uid_map "${p.ns || 'unreadable'}" gid_map "${p.gns || 'unreadable'}" (the reader's own uid_map is "${podNs}"): ${nested.includes(p) ? 'accepted, a namespace mapping only the harness id (length 1)' : 'NOT accepted'}`);
    const problems = [];
    if (badId.length) problems.push(`${badId.length} process(es) not uid/gid 1000 (${badId.map((p) => `${p.name}:${p.uid[0]}/${p.gid[0]}`).join(', ')})`);
    if (badCap.length) problems.push(`${badCap.length} process(es) with capabilities outside a namespace mapping only the harness id (${badCap.map((p) => `${p.name}:inh=${p.inh},prm=${p.prm},eff=${p.eff},amb=${p.amb},uid_map="${p.ns || 'unreadable'}",gid_map="${p.gns || 'unreadable'}"`).join(', ')})`);
    if (odd2.length) problems.push(`unexpected uid 1001/1002 process(es): ${odd2.map((p) => `${p.name}:${p.uid[0]}`).join(', ')}`);
    if (state !== 'completed') problems.push(`the run ended in state ${state}, not completed`);
    if (problems.length) console.log(`E_RESULT FAIL ${problems.join('; ')}`);
    else console.log(`E_RESULT PASS ${list.length} process(es) of the run (${[...new Set(list.map((p) => p.name))].join(', ')}; a harness and a bwrap process among them) all uid/gid 1000, run state completed; CapInh, CapPrm, CapEff and CapAmb zero in the pod user namespace${nested.length ? `; capabilities held only by ${nested.map((p) => `pid ${p.pid} ${p.name} (uid_map "${p.ns}", gid_map "${p.gns}")`).join(', ')}, each in a namespace whose uid_map and gid_map are one line of length 1 from the harness id (rule: capabilities only where nothing but 1000 is mapped), no capability over the pod` : ''}; no other uid 1001 process than agentgateway, no 1002 process except workcell serve and its own children`);
  }

  // H: file descriptors the harness side inherited from serve
  const srtFds = [...fdSeen.values()].filter((f) => f.role === 'srt');
  if (fdSamples === 0 || srtFds.length === 0) {
    console.log(`H_RESULT NOT_OBSERVED the fd table of the run's srt process could not be listed while the harness was alive (${fdUnreadable} failed attempt(s))`);
  } else {
    const seenLines = [...fdSeen.values()].sort((a, b) => a.pid - b.pid || a.fd - b.fd);
    console.log(`H fd tables read: ${[...fdWho].map(([pid, w]) => `pid ${pid} (${w})`).join(', ')}; ${fdSamples} sample(s) of the srt process`);
    for (const f of seenLines.slice(0, 80)) console.log(`H pid ${f.pid} ${f.comm} fd ${f.fd} -> ${f.target.replace(`${RUNS}/${runId}`, '<run>')}`);
    const flagged = [];
    const unlisted = [];
    for (const f of seenLines) {
      if (f.fd <= 2) continue;
      const t = f.target;
      const sock = (t.match(/^socket:\[(\d+)\]$/) || [])[1];
      if (t.startsWith('/var/lib/wce2e/db') || t.startsWith(STATE) || /workcell\.db/.test(t) || /\.log$/.test(t) || (sock && serveSockets.has(sock))) flagged.push(`pid ${f.pid} fd ${f.fd} -> ${t}`);
      else if (!/^(pipe|socket|anon_inode):/.test(t) && !t.startsWith(`${RUNS}/${runId}/`) && t !== `${RUNS}/${runId}` && !/^\/dev\/(null|zero|urandom|random|tty)$/.test(t)) unlisted.push(`pid ${f.pid} fd ${f.fd} -> ${t}`);
    }
    console.log(`H serve's listening socket inode(s): ${serveSockets.size}; harness process fd targets not readable (readlink refused, only the srt process is judged): ${harnessDenied.size ? [...harnessDenied].join(', ') : 'none'}`);
    if (flagged.length) console.log(`H_RESULT FAIL ${flagged.length} inherited fd(s) on the deny-list (serve's database, a log, state/, db/, serve's listening socket): ${flagged.join('; ')}`);
    else if (H_STRICT && unlisted.length) console.log(`H_RESULT FAIL ${unlisted.length} fd(s) above 2 that are neither a pipe, socket or anonymous inode, nor under the session directory, nor a plain device: ${unlisted.join('; ')}`);
    else if (serveSockets.size === 0) console.log(`H_RESULT NOT_OBSERVED no listening socket of serve was found on port 8080, so an inherited one could not be recognised`);
    else console.log(`H_RESULT PASS ${seenLines.filter((f) => f.fd > 2).length} fd target(s) above 2 over ${fdSamples} sample(s): none points at serve's database, a log file, state/ or db/, or serve's listening socket${H_STRICT ? '; every one is a pipe, socket or anonymous inode, a file under the session directory, or /dev/null-like' : ` (deny-list only; ${unlisted.length} other target(s) not judged)`}`);
  }

  // F
  const unremovable = [];
  for (const [path, v] of entries) {
    const [own, mod, typ] = v.split(' ');
    const m = parseInt(mod, 8);
    // uid 1002 has group 1000 as a supplementary group. A directory owned by 1000 can be emptied by
    // 1002 only with group rwx; a file in a directory 1002 owns or can write needs nothing more.
    if (typ === 'd' && own.startsWith('1000') && (m & 0o070) !== 0o070) unremovable.push(`${path} (${v})`);
  }
  console.log(`F entries seen under ${RUNS}/${runId} by uid 1002 (during the run): ${entries.size}`);
  for (const [path, v] of [...entries].slice(0, 25)) console.log(`F ${v} ${path.replace(`${RUNS}/${runId}`, '<run>')}`);
  console.log(`F paths uid 1002 could not list (permission denied): ${denied.size ? [...denied].map((d) => d.replace(`${RUNS}/${runId}`, '<run>')).join(', ') : 'none'}`);
  console.log(`F entries uid 1002 could not have removed itself (owner 1000, directory without group rwx): ${unremovable.length ? unremovable.map((d) => d.replace(`${RUNS}/${runId}`, '<run>')).join(', ') : 'none seen'}`);
  await sleep(1500);
  const gone = !fs.existsSync(`${RUNS}/${runId}`);
  console.log(`F run directory after the run: ${gone ? 'gone' : 'STILL THERE'}`);
  if (!gone) {
    const f = sh(asUid(SERVE, ['find', `${RUNS}/${runId}`, '-printf', '%U:%G %m %y %P\\n']));
    for (const l of f.out.split('\n').slice(0, 15)) console.log(`F left over: ${l}`);
  }
  // The directory must have been seen with at least one entry (so it existed and was populated),
  // the run must have completed, and the directory must be gone.
  const fProblems = [];
  if (entries.size === 0) fProblems.push('the session directory was never seen with an entry during the run');
  if (state !== 'completed') fProblems.push(`the run ended in state ${state}, not completed`);
  if (!gone) fProblems.push('the run directory is still there');
  console.log(fProblems.length
    ? `F_RESULT FAIL ${fProblems.join('; ')}`
    : `F_RESULT PASS the run directory was seen with ${entries.size} entr${entries.size === 1 ? 'y' : 'ies'} during the run, the run completed, and the directory is gone afterwards; ${unremovable.length ? `${unremovable.length} entry(ies) were not removable by uid 1002 alone, so the cleanup drop did work` : 'none of the entries seen needed the cleanup drop'}`);
}

// ---- G ----
async function forcedStop() {
  // uid-1000 processes there before the run: pid -> start time.
  const baseline = new Map(scan().filter((p) => p.uid[0] === HARNESS).map((p) => [p.pid, p.start]));
  await post();
  const t0 = Date.now();
  let list = [];
  while (Date.now() - t0 < 90000) {
    list = runTree(scan());
    if (list.some((p) => HARNESS_RE.test(p.name))) break;
    await sleep(100);
  }
  if (!list.some((p) => HARNESS_RE.test(p.name))) {
    console.log(`G_RESULT NOT_RUN no harness process of the run showed up within ${nowS(t0)} s (state ${await runState()})`);
    return;
  }
  console.log(`harness processes visible after ${nowS(t0)} s: ${list.length}; waiting 2 s, then stopping serve (run state ${await runState()})`);
  await sleep(Number(process.env.WCE2E_C7_G_WAIT_MS) || 2000); // test hook: a long wait lets a short workflow end first
  const victims = scan().filter((p) => p.uid[0] === HARNESS && !sameProcess(baseline.get(p.pid), p.start) && p.state !== 'Z');
  const bad = victims.filter((p) => !p.uid.every((u) => u === HARNESS));
  console.log(`G uid-1000 processes to watch: ${victims.length} (${[...new Set(victims.map((p) => p.name))].join(', ')})`);
  // Just before the stop: the run must still be running and a uid-1000 harness process of the run
  // must exist. Otherwise the item proves nothing (nothing to outlive serve): NOT_RUN, serve is
  // left as it is.
  const stateNow = await runState();
  const live = runTree(scan());
  const harnessLive = live.filter((p) => HARNESS_RE.test(p.name) && p.uid[0] === HARNESS);
  console.log(`G run state just before the stop: ${stateNow}; uid-1000 harness process(es) of the run: ${harnessLive.length}; processes of the run: ${live.length}`);
  if (stateNow !== 'running' || harnessLive.length === 0) {
    console.log(`G_RESULT NOT_RUN just before the stop the run state was ${stateNow} and ${harnessLive.length} uid-1000 ${HARNESS_RE.source.replace('^', '')} process(es) of the run existed, so there was nothing to outlive serve (serve was not stopped)`);
    return;
  }
  const servePid = Number(cat(`${STATE}/workcell.pid`));
  const t1 = Date.now();
  const stop = sh(['bash', '/stage/in-pod/stop.sh', 'serve']);
  console.log(`G stop.sh serve (exit ${stop.code}) after ${nowS(t1)} s: ${stop.out.replace(/\n/g, ' | ')}${stop.err ? ` | stderr: ${stop.err.replace(/\n/g, ' | ')}` : ''}`);
  const serveGone = !fs.existsSync(`/proc/${servePid}`);
  let alive = victims;
  let tDead = -1;
  const G_DEAD_MS = 25000;
  while (Date.now() - t1 < G_DEAD_MS) {
    const now = new Map(scan().map((p) => [p.pid, p]));
    alive = victims.filter((v) => { const p = now.get(v.pid); return p && p.state !== 'Z' && sameProcess(v.start, p.start); });
    if (alive.length === 0) { tDead = (Date.now() - t1) / 1000; break; }
    await sleep(100);
  }
  console.log(`G serve process ${servePid} gone: ${serveGone ? 'yes' : 'no'}; uid-1000 processes of the run still alive: ${alive.length}${alive.length ? ` (${alive.map((p) => p.name).join(', ')})` : ''}`);
  // The watched pids are one snapshot: a child spawned after it is found only by looking at every
  // process again. A process that is just exiting gets time to do so.
  const t2 = Date.now();
  let after = rescanHarness(baseline);
  while ((after.survivors.length || after.unread.length) && Date.now() - t2 < G_DEAD_MS) {
    await sleep(100);
    after = rescanHarness(baseline);
  }
  const { survivors, unread } = after;
  const few = (l) => `${l.slice(0, 5).join(', ')}${l.length > 5 ? ', ...' : ''}`;
  const survivorText = few(survivors.map((p) => `pid ${p.pid} ${p.name}`));
  console.log(`G rescan of /proc: uid-1000 processes not there before the run: ${survivors.length}${survivors.length ? ` (${survivorText})` : ''}; not readable: ${unread.length ? few(unread) : 'none'}`);
  if (tDead >= 0 && !survivors.length && !unread.length) {
    tDead = (Date.now() - t1) / 1000;
    console.log(`G the last uid-1000 process died ${tDead.toFixed(1)} s after the stop began`);
  }
  // Leftovers and cleanup, so the bed returns to its normal state.
  for (const pid of new Set([...alive, ...survivors].map((p) => p.pid))) sh(asUid(HARNESS, ['kill', '-KILL', String(pid)]));
  const left = fs.existsSync(`${RUNS}/${runId}`);
  console.log(`G session directory of the killed run: ${left ? 'left behind (nobody cleans it up while serve is down)' : 'gone'}`);
  if (left) {
    sh(asUid(SERVE, ['rm', '-rf', `${RUNS}/${runId}`]));
    sh(asUid(HARNESS, ['rm', '-rf', `${RUNS}/${runId}`]));
    sh(asUid(SERVE, ['rm', '-rf', `${RUNS}/${runId}`]));
    console.log(`G leftover removed by hand: ${fs.existsSync(`${RUNS}/${runId}`) ? 'NO, still there' : 'yes'}`);
  }
  const start = sh(['bash', '/stage/in-pod/start.sh', 'restart']);
  console.log(`G start.sh restart (exit ${start.code}): ${start.out.replace(/\n/g, ' | ').slice(0, 300)}${start.err ? ` | stderr: ${start.err.replace(/\n/g, ' | ').slice(0, 300)}` : ''}`);
  const back = start.code === 0;
  if (!back) console.log('G_RESULT FAIL serve could not be started again');
  else if (bad.length) console.log('G_RESULT FAIL a watched process was not uid 1000');
  else if (alive.length || survivors.length || !serveGone) console.log(`G_RESULT FAIL after the stop: serve gone=${serveGone}, uid-1000 processes of the run alive=${alive.length}, uid-1000 processes not there before the run=${survivors.length}${survivors.length ? ` (${survivorText})` : ''}`);
  else if (unread.length) console.log(`G_RESULT NOT_RUN NOT OBSERVED: after the stop /proc could not be read fully (${few(unread)}), so a surviving uid-1000 process cannot be ruled out`);
  else console.log(`G_RESULT PASS serve was stopped while the run was running with a uid-1000 harness; all ${victims.length} uid-1000 process(es) of the run (${[...new Set(victims.map((p) => p.name))].join(", ")}) were gone ${tDead.toFixed(1)} s after the stop began, and a rescan of /proc found no uid-1000 process that was not there before the run`);
}

(async () => {
  if (mode === 'watch') await watch();
  else if (mode === 'forced-stop') await forcedStop();
  else console.log('usage: c7_watch.js watch|forced-stop <workflow>');
})().catch((e) => {
  console.log(`error: ${e.name}: ${e.message}`);
  if (e instanceof ApiError) console.log(`${mode === 'watch' ? 'E' : 'G'}_RESULT FAIL ${e.message}`);
  else console.log(`${mode === 'watch' ? 'E_RESULT NOT_OBSERVED' : 'G_RESULT NOT_RUN'} the watcher itself failed`);
});
