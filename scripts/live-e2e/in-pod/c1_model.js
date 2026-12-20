// Check 1, in the pod and OUTSIDE the sandbox: one minimal /v1/messages request through the model
// proxy, in the shape ADR-0011 gives a subscription token: only the placeholder as Authorization,
// the OAuth beta header, and the Claude Code system line. The proxy must attach the real token.
// Prints evidence lines and one `RESULT <PASS|FAIL> <sentence>` line. Prints no headers.
'use strict';
const PLACEHOLDER = 'workcell-placeholder-not-a-secret';
const PROXY = 'http://model-proxy.workcell.internal:4000';
const MODEL = process.env.WCE2E_MODEL || 'claude-haiku-4-5';
const body = JSON.stringify({
  model: MODEL,
  max_tokens: 16,
  system: "You are Claude Code, Anthropic's official CLI for Claude.",
  messages: [{ role: 'user', content: 'Reply with the single word: pong' }],
});
const headers = {
  'content-type': 'application/json',
  'anthropic-version': '2023-06-01',
  'anthropic-beta': 'oauth-2025-04-20',
  authorization: `Bearer ${PLACEHOLDER}`,
  'x-app': 'cli',
  'user-agent': 'claude-cli/2.1.353 (external, cli)',
};

async function send(url, ms) {
  const res = await fetch(url, {
    method: 'POST',
    headers,
    body,
    signal: AbortSignal.timeout(ms),
  });
  const text = await res.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* not JSON */ }
  return { status: res.status, json, text };
}

(async () => {
  let main;
  try {
    main = await send(`${PROXY}/v1/messages`, 60000);
  } catch (e) {
    console.log(`request via proxy: error ${e.name}: ${e.message}`);
    console.log('RESULT FAIL the request through the model proxy did not complete');
    return;
  }
  const j = main.json;
  console.log(`request via ${PROXY}/v1/messages with the placeholder only: HTTP ${main.status}`);
  if (main.status === 200 && j && Array.isArray(j.content)) {
    const t = j.content.map((c) => c.text || '').join('').trim().slice(0, 40);
    console.log(`reply: model=${j.model} stop_reason=${j.stop_reason} text="${t}"`);
    console.log(`usage: input_tokens=${j.usage?.input_tokens} output_tokens=${j.usage?.output_tokens}`);
  } else {
    const err = j && j.error ? `${j.error.type}: ${j.error.message}` : main.text.slice(0, 120);
    console.log(`error body: ${err}`);
  }
  // Control: the same request straight to the API, no proxy, so nothing injects the token.
  let control = 'not run';
  try {
    const c = await send('https://api.anthropic.com/v1/messages', 15000);
    control = `HTTP ${c.status}`;
    console.log(`control, same request direct to api.anthropic.com (no injection): ${control}`);
  } catch (e) {
    control = `no answer (${e.name}${e.cause && e.cause.code ? ' ' + e.cause.code : ''})`;
    console.log(`control, same request direct to api.anthropic.com: ${control} (pod has no direct egress or it timed out)`);
  }
  const replied = main.status === 200 && j && Array.isArray(j.content) && j.content.length > 0;
  if (!replied) {
    console.log(`RESULT FAIL HTTP ${main.status} from the proxy, not a 200 model reply`);
  } else if (control === 'HTTP 401') {
    console.log('RESULT PASS the proxy turned a placeholder-only request into a real 200 model reply; the same request sent direct to the API was refused with 401');
  } else if (control.startsWith('no answer')) {
    console.log(`RESULT PASS the proxy turned a placeholder-only request into a real 200 model reply; the direct control was inconclusive (${control})`);
  } else {
    console.log(`RESULT FAIL the proxy got a 200 reply, but the direct control answered ${control} instead of 401, so the injection is not shown`);
  }
})();
