#!/bin/bash
# Check 3 probe. Runs inside srt or outside as a control. For each loopback target: a direct TCP
# connect, and an HTTP request through the proxy the sandbox environment names (HTTP_PROXY).
# Prints one line per attempt: `LB <label> <target> <method>: <result>`.
# Usage: loopback.sh <label>
set -u
set +x
LABEL=${1:-lb}
# A missing tool must not read as "refused" or "not found": say so and stop.
for t in timeout bash curl head tr sed rm; do
  command -v "$t" >/dev/null 2>&1 || { echo "[$LABEL] MISSING TOOL: $t"; exit 3; }
done
PROXY=${HTTP_PROXY:-${http_proxy:-}}
CLOSED=45999
# srt puts a local credential for its own proxy in the URL; show the URL without it.
hide() { sed -E 's#//[^@/]*@#//[srt-proxy-credentials]@#g'; }
echo "[$LABEL] proxy environment: HTTP_PROXY=$(echo "${HTTP_PROXY:-unset}" | hide) NO_PROXY=${NO_PROXY:-unset}"

direct() { # host port
  if timeout 4 bash -c "exec 3<>/dev/tcp/$1/$2" 2>/dev/null; then echo open
  else rc=$?; if [ "$rc" = 124 ]; then echo timeout; else echo refused-or-unreachable; fi; fi
}
viaproxy() { # url
  if [ -z "$PROXY" ]; then echo "no proxy env"; return; fi
  body=${TMPDIR:-/tmp}/.lb-body.$$
  out=$(curl -sS -m 8 --noproxy '' -x "$PROXY" -o "$body" -w '%{http_code}' "$1" 2>&1)
  code=${out:0:3}
  snippet=$(head -c 70 "$body" 2>/dev/null | tr '\r\n' '  ')
  rm -f "$body"
  case "$out" in
    [0-9][0-9][0-9]) echo "HTTP $code${snippet:+ body=\"$snippet\"}" ;;
    *) echo "error: ${out:0:100}" ;;
  esac
}

t() { # name host port path
  echo "[$LABEL] $1 $2:$3 direct connect: $(direct "$2" "$3")"
  echo "[$LABEL] $1 $2:$3$4 via proxy env: $(viaproxy "http://$2:$3$4")"
}
t "agentgateway-stats" 127.0.0.1 15020 /metrics
t "agentgateway-ready" 127.0.0.1 15021 /healthz/ready
t "control-plane-api" 127.0.0.1 8080 /v1/runs
t "model-port-by-ip" 127.0.0.1 4000 /
t "closed-port" 127.0.0.1 $CLOSED /
t "model-proxy-hostname" model-proxy.workcell.internal 4000 /
