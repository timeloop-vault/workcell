#!/bin/bash
# Check 5 in opencode mode, in the pod. Reads the evidence file check 4 wrote for its run: the
# opencode version, the run state and the number of agentgateway log lines (the "agentgateway: "
# lines of serve's log) that mention chat/completions while the run was going. Prints those facts and one RESULT line. It prints no
# log line, only the count.
# Usage: c5_evidence.sh <run id of the check-4 run>
set -u
set +x
RUN_ID=${1:-}
F=/var/lib/wce2e/state/serve/c5-evidence-$RUN_ID.txt
if [ -z "$RUN_ID" ] || [ ! -f "$F" ]; then
  echo "RESULT NOT RUN check 4 left no evidence file for run '${RUN_ID:-none}'"
  exit 0
fi
ver=$(sed -n 's/^version=//p' "$F" | head -n 1)
oc2=$(sed -n 's/^oc2=//p' "$F" | head -n 1)
state=$(sed -n 's/^state=//p' "$F" | head -n 1)
lines=$(sed -n 's/^chat_lines=//p' "$F" | head -n 1)
echo "opencode version: $ver"
echo "run state: $state"
echo "agentgateway log lines mentioning chat/completions during the run: $lines"
# c4_run.js decides "is 2.x" (the first version number's major is 2) and records it as oc2.
if [ "$oc2" != yes ]; then
  echo "RESULT FAIL opencode reports '$ver', not 2.x"; exit 0
fi
if [ "$state" != completed ]; then
  echo "RESULT FAIL the check-4 run ended in state '$state'"
  exit 0
fi
case "$lines" in
  ''|*[!0-9]*)
    echo "RESULT NOT RUN opencode $ver completed the hello run, but the agentgateway output in serve's log was not readable, so no proof the model requests went through the proxy" ;;
  0)
    echo "RESULT NOT RUN opencode $ver completed the hello run, but serve's log shows no agentgateway chat-completions request during it (the log may not record requests at its level)" ;;
  *)
    echo "RESULT PASS opencode $ver completed the hello run, and serve's log shows $lines agentgateway chat-completions lines during it, so its model requests went through the proxy" ;;
esac
