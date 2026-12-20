// Check 1 in opencode mode, in the pod and OUTSIDE the sandbox: one small non-streaming
// /v1/chat/completions request through the model proxy with only the placeholder as bearer. The
// proxy must attach the real API key. Controls go straight to the upstream: the same request with
// no Authorization header and with the placeholder bearer must both be refused (401 or 403).
// Needs WCE2E_MODEL and WCE2E_UPSTREAM (base URL ending in /v1). Prints short status lines and one
// `RESULT <PASS|FAIL> <sentence>` line. Never prints a response body, a header or the upstream host.
'use strict';
const PLACEHOLDER = 'workcell-placeholder-not-a-secret';
const PROXY = 'http://model-proxy.workcell.internal:4000';
const MODEL = process.env.WCE2E_MODEL || '';
const UPSTREAM = (process.env.WCE2E_UPSTREAM || '').replace(/\/+$/, '');
if (!MODEL || !UPSTREAM) {
  console.log('RESULT FAIL WCE2E_MODEL or WCE2E_UPSTREAM is not set in the pod call');
  process.exit(0);
}
const body = JSON.stringify({
  model: MODEL,
  max_tokens: 8,
  stream: false,
  messages: [{ role: 'user', content: 'Reply with the single word: pong' }],
});

async function send(url, authorization, ms) {
  const headers = { 'content-type': 'application/json' };
  if (authorization) headers.authorization = authorization;
  const res = await fetch(url, { method: 'POST', headers, body, signal: AbortSignal.timeout(ms) });
  const text = await res.text();
  let json = null;
  try { json = JSON.parse(text); } catch { /* not JSON */ }
  return { status: res.status, json };
}

const why = (e) => `${e.name}${e.cause && e.cause.code ? ' ' + e.cause.code : ''}`;

// A control: returns { label, status } where status is a number or null (no answer).
async function control(label, authorization) {
  try {
    const c = await send(`${UPSTREAM}/chat/completions`, authorization, 20000);
    console.log(`control, direct to the upstream, ${label}: HTTP ${c.status}`);
    return { label, status: c.status };
  } catch (e) {
    console.log(`control, direct to the upstream, ${label}: no answer (${why(e)})`);
    return { label, status: null };
  }
}

(async () => {
  let main;
  try {
    main = await send(`${PROXY}/v1/chat/completions`, `Bearer ${PLACEHOLDER}`, 90000);
  } catch (e) {
    console.log(`request via proxy: error ${why(e)}`);
    console.log('RESULT FAIL the request through the model proxy did not complete');
    return;
  }
  const j = main.json;
  console.log(`request via ${PROXY}/v1/chat/completions with the placeholder only: HTTP ${main.status}`);
  const replied = main.status === 200 && j && Array.isArray(j.choices) && j.choices.length > 0;
  if (replied) {
    console.log(`reply: choices=${j.choices.length} finish_reason=${j.choices[0].finish_reason}`);
    console.log(`usage: completion_tokens=${j.usage && j.usage.completion_tokens}`);
  } else {
    const t = j && j.error && typeof j.error.type === 'string' ? j.error.type.slice(0, 40) : 'no error type';
    console.log(`error kind: ${t}`);
  }
  const none = await control('no Authorization header', null);
  const ph = await control('placeholder bearer', `Bearer ${PLACEHOLDER}`);
  if (!replied) {
    console.log(`RESULT FAIL HTTP ${main.status} from the proxy, not a 200 reply with a choices array`);
    return;
  }
  const open = [none, ph].filter((c) => c.status === 200);
  if (open.length > 0) {
    console.log(`RESULT FAIL upstream does not check the key (answered 200 to: ${open.map((c) => c.label).join(', ')}), so the injection is not shown`);
    return;
  }
  const noAnswer = [none, ph].filter((c) => c.status === null);
  if (noAnswer.length > 0) {
    console.log(`RESULT FAIL the control got no answer (${noAnswer.map((c) => c.label).join(', ')}); a refusal was not shown`);
    return;
  }
  const odd = [none, ph].filter((c) => c.status !== 401 && c.status !== 403);
  if (odd.length > 0) {
    console.log(`RESULT FAIL the control answered ${odd.map((c) => `HTTP ${c.status} (${c.label})`).join(', ')} instead of 401 or 403`);
    return;
  }
  console.log(`RESULT PASS the proxy turned a placeholder-only request into a 200 chat reply; the same request sent direct to the upstream was refused (HTTP ${none.status} without a key, HTTP ${ph.status} with the placeholder)`);
})().catch((e) => {
  console.log(`error: ${e.name}`);
  console.log('RESULT FAIL the check itself failed to run');
});
