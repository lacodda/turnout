# ADR 0041: An assistant reads turnout over MCP, and only reads

- Status: accepted
- Date: 2026-11-28
- Since v1.10.0 the protocol is spoken by `lacodda-mcp`, the crate the line's servers share, by the same reasoning written down once ([rigger's ADR 0013](https://github.com/lacodda/rigger/blob/main/docs/adr/0013-one-mcp-server-for-the-line.md)); what the tools are and that they only read stands as written

## Context

An assistant asked why an app does not load needs what `status`, `ps`, `logs` and now the gateway's request log say - and got it only as whatever the person thought to paste. The views every reporting command builds (ADR 0020) were made with this in mind: one shape per fact, secrets never in it.

Two questions: how the assistant gets at them, and whether it may act as well as look.

## Decision

**`turnout mcp` serves the views over MCP** - JSON-RPC 2.0 on standard input and output, one message per line, the transport MCP defines for a local server. The protocol is spoken directly, as rigger speaks it: the stdio half of MCP is `initialize`, `ping`, `tools/list` and `tools/call`, and turnout's views are read synchronously anyway; an SDK would bring an async runtime and a dependency tree for four methods. Standard output carries protocol and nothing else - the progress module is told to keep it for data, as for `--json` (ADR 0030).

**Every tool reads, and none changes anything.** `status`, `ps`, `show` (the entities by kind), `journal`, `requests`, `logs`, `history`, `doctor` (the local checklist, without `--fix`) and `report`. Each answers with the view its command prints with `--json` - no third shape. Switching a stand, deploying, stopping a job, writing a cookie stay with the person: they change what other people's requests reach, and an assistant that suggests the command is enough. The tools carry `readOnlyHint` so a client can let them run without asking.

**A tool that fails answers with its reason as an error result**, not a protocol error: the assistant is the one who can act on "no app named that".

**`turnout report` writes the same facts down** for a conversation with no MCP: markdown by default, the view with `--json`, `--copy` to the clipboard.

## Consequences

- An assistant sees what the person sees, without secrets: the views never held them.
- `doctor --server` is not a tool: it signs in over SSH, which may need a host key confirmed or a password typed - a terminal's business.
- A view that changes shape changes what the assistant reads; that is already a breaking change by ADR 0020.
- Writing tools, if they ever come, are a decision of their own.
