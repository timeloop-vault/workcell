// Write the srt settings the engine would write for agent `coder` with cwd /work, from the
// engine config (crates/workcell-engine/src/acp/session.rs srt_settings_json), for the case where
// the check-4 session directory is gone. Usage: node mksettings.js <session-dir>
// Prints the settings path.
'use strict';
const fs = require('node:fs');
const path = require('node:path');
const dir = process.argv[2];
const cfg = JSON.parse(fs.readFileSync('/stage/gen/engine.json', 'utf8'));
const home = path.join(dir, 'home');
const tmp = path.join(dir, 'tmp');
fs.mkdirSync(home, { recursive: true, mode: 0o700 });
fs.mkdirSync(tmp, { recursive: true, mode: 0o700 });
const settings = {
  enableWeakerNestedSandbox: cfg.sandbox.weaker_nested,
  network: { allowedDomains: cfg.sandbox.allowed_domains, deniedDomains: [] },
  filesystem: { denyRead: cfg.sandbox.deny_read, allowWrite: ['/work', home, tmp], denyWrite: [] },
};
const file = path.join(dir, 'srt-settings.json');
fs.writeFileSync(file, JSON.stringify(settings, null, 2) + '\n');
console.log(file);
