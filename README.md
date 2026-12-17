# Workcell

Workcell is a general-purpose, self-contained unit that takes a task and works through it using a designable workflow and agent definitions, all inside one container (a kind or Kubernetes pod) with security built in. A workflow engine and a small control plane (A2A, MCP, REST) start sandboxed agent harnesses over ACP. MCP and model proxies inject secrets on the way out through a controlled egress, so no secrets enter the sandbox. Harness and workflow config is generic and generated per harness. Chat is possible but secondary. The name comes from manufacturing: a work cell is one fenced station where a controller sequences several workers.

Status: early design.
