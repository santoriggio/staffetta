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

It answers even if nobody is signed in. `account` then has `"tokenSource": "none"`,
which is missing for who is signed in.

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

Checked on 28 December 2026 with `cursor-agent` 2026.12.23 on macOS, on a
legacy Pro+ plan. `cursor-agent` over ACP was chosen: it answers every need
below except the two listed at the end. Grok Build (`grok`) was not tried.

**Starting it.** `cursor-agent --trust acp` speaks the
[Agent Client Protocol](https://agentclientprotocol.com): JSON-RPC, one message
per line. The order is `initialize`, `session/new`, then
`session/set_config_option` and `session/prompt`. Without `--trust` it refuses
any folder that was never opened in it.

**Subscription.** The stored login is enough. Models of other vendors that the
plan includes are listed and selectable.

**Models and options.** Send `_meta.parameterizedModelPicker: true` among the
client capabilities. `session/new` then lists the models in the config option
`model`, without their variants. Setting the model returns the options that
model has, each with its values and the current one:

| Model | Options |
| --- | --- |
| `claude-opus-4-8` | `thinking`, `context` (300k, 1m), `effort` |
| `gpt-6.2-sol` | `context` (272k, 1m), `reasoning`, `fast` |
| `composer-2.5` | `fast` |

An option the model does not have is an error. The answer reports the values in
use, so the adapter compares them with what was asked.

Reading the options of all 60 models takes about half a minute, because each one
has to be set. Read them for one model at a time.

⚠️ Setting a model or an option also saves it as the user's default for the
interactive CLI. `CURSOR_CONFIG_DIR` pointed at an empty folder avoids that and
keeps the login, which is stored elsewhere on macOS. Check the login again on
Windows and Linux.

**Our tool server.** `session/new` takes `mcpServers`. Calls ask for permission
with the title `<server>-<tool>: <tool>`.

**Permissions.** `session/request_permission` offers `allow_once`,
`allow_always` and `reject_once`. Shell commands and MCP tools ask. Reading and
searching in the project does not. A refused call is reported as `completed`.

**What it cannot do.**

- The standard instructions cannot be replaced. Ours go at the top of the prompt.
- Built-in read and search tools cannot be turned off, and the user's own MCP
  servers and plugins stay visible to the agent.
- The answer to a prompt carries no token counts.
- The result of an MCP tool reaches the agent, but we only see
  `{"success": true}`, so the log cannot show it.
- Without a connection to `api2.cursor.sh`, `session/new` fails with "Failed to
  initialize session services", while `cursor-agent status` still says that you
  are logged in.
