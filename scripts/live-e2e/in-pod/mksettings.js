// Write the srt settings the engine would write for agent `coder` with cwd /work, from the
// engine config (crates/workcell-engine/src/acp/session.rs srt_settings_json), for the case where
// the check-4 session directory is gone. Usage: node mksettings.js <session-dir>
// WCE2E_API_TOKEN_FILE is the path serve got as --auth-token-file: serve adds it to denyRead
// (crates/workcell/src/serve.rs deny_token_file). Prints the settings path.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const dir = process.argv[2];
const cfg = JSON.parse(fs.readFileSync('/stage/gen/engine.json', 'utf8'));
const home = path.join(dir, 'home');
const tmp = path.join(dir, 'tmp');
fs.mkdirSync(home, { recursive: true, mode: 0o700 });
fs.mkdirSync(tmp, { recursive: true, mode: 0o700 });
// As serve does: after the config's entries, the absolute path and then the resolved one, each only
// if not already listed.
// path.resolve collapses `..`, serve's std::path::absolute keeps it on Unix: same only without `..`.
const denyRead = [...cfg.sandbox.deny_read];
const tokenFile = process.env.WCE2E_API_TOKEN_FILE;
for (const p of [path.resolve(tokenFile), fs.realpathSync(tokenFile)]) {
  if (!denyRead.includes(p)) denyRead.push(p);
}
const settings = {
  enableWeakerNestedSandbox: cfg.sandbox.weaker_nested,
  network: { allowedDomains: cfg.sandbox.allowed_domains, deniedDomains: [] },
  filesystem: { denyRead, allowWrite: ['/work', home, tmp], denyWrite: [] },
};
const file = path.join(dir, 'srt-settings.json');
fs.writeFileSync(file, JSON.stringify(settings, null, 2) + '\n');
console.log(file);
