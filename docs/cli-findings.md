# What the CLIs do

Facts checked by running the real CLIs, not read from documentation. The
adapters rely on them, so repeat the checks when a CLI changes behavior.

## Claude Code

Checked on 28 December 2026 with version 2.1.355 on macOS.

**Starting it.** One run is one process that speaks JSON lines both ways:

    claude -p --input-format stream-json --output-format stream-json --verbose

**Subscription.** With the environment cleaned of `ANTHROPIC_*` variables, the
run starts with the stored login and the `init` message reports
`"apiKeySource": "none"`. Rate limit messages refer to the plan windows
(`five_hour`, `seven_day`). `total_cost_usd` is an estimate at list price, not
a charge.

**Models and options.** Sending this line returns the models of the account
without calling a model:

    {"type":"control_request","request_id":"1","request":{"subtype":"initialize"}}

The answer has `response.response.models`. Each entry carries `value` (what
`--model` takes), `resolvedModel`, `displayName`, `description` and what it
supports: `supportsEffort` with `supportedEffortLevels`, `supportsFastMode`,
`supportsAdaptiveThinking`, `supportsThinkingOff`. Fields are absent when they
do not apply, and levels differ between models. `overflow: true` marks older
models. This message has no public specification, so parse it leniently.

**Instructions.** `--system-prompt` replaces the standard ones. Adding
`--setting-sources ""` and `--disable-slash-commands` keeps the user's own
settings and skills out of the run.

**Built-in tools.** `--tools ""` leaves none, `--tools "Bash,Read"` only those.

**Our tool server.** `--mcp-config` with `--strict-mcp-config` loads only the
servers of this run. Tools appear as `mcp__<server>__<tool>`.

**Permissions.** With `--permission-prompt-tool stdio` the run pauses and sends
a `control_request` with subtype `can_use_tool`, the tool name and its input.
MCP tools ask too, ours included. The answer goes back on standard input:

    {"type":"control_response","response":{"subtype":"success","request_id":"…",
     "response":{"behavior":"deny","message":"…"}}}

A denied call reaches the model as a failed tool result and the run goes on.

**Not checked yet.** Turning on fast mode: the CLI reports
`sdk_opt_in_required`, so listing it is not enough to use it.

## Cursor

Not checked yet. The checks are task 3.0 in the roadmap.
