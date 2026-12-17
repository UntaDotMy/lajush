# AXP experiment (test branch, not for merge)

Date: 18 December 2026. AXP Agent Execution Protocol `v1.0.0-beta.1`
(ml-rust/axp), binary SHA-256 verified against the release digest.
MCP servers mounted unchanged through a static AXP mount plus a small
bridge program, because `axp serve` static mounts do not speak the MCP
wire protocol themselves and only one `--mcp-config` file is accepted.

## Measured on one Linux VM

| Measurement | MCP direct | AXP |
|---|---|---|
| Discovery bytes | lajush `tools/list` 2,837 B; codegraphV 8,222 B | `axp.index` 215 B (2 granted tools) + `axp.describe` 131 B |
| lajush `run` echo latency | p50 0.1 ms, p95 0.7 ms (persistent stdio, n=30) | `job.start` wait p50 126.1 ms, p95 243.3 ms (n=30, output needs a second attach request) |
| Session setup | initialize 18.4 ms lajush, 72.6 ms codegraphV | `session.open` 2.3 ms |
| Server RSS | per-process MCP server | `axp serve` about 14.9 MB |

## Findings

- Discovery is far smaller through AXP, but the static mount schema
  supplied here was generic (`additionalProperties: true`), so real
  tool schemas would add bytes and the bridge loses schema fidelity.
- Call latency through AXP is two to three orders of magnitude higher
  in this setup: each call spawns the bridge, which spawns the MCP
  server and runs initialize. A persistent bridge would narrow this.
- `kernel-lsm` sandbox fails closed: binaries outside the workspace
  were refused (Permission denied); copying the product binaries into
  the workspace made calls succeed. Reading `/etc/hostname` and files
  outside the workspace was denied. Calling a tool without its
  `tool:<name>` grant was denied with `-32002`.
- Grants are reported with their enforcer (`os` for `fs.read`,
  `runtime` for `tool:` grants).

## Verdict

Keep MCP as the primary protocol. AXP discovery and grant model are
worth adapting; native AXP support is not justified while AXP is beta
and per-call latency through a bridge is this high. Revisit at AXP
1.0.0 or with a persistent bridge measurement.
