# Staffetta

A bare harness for coding agents, in your terminal.

Staffetta connects the CLIs you already use (Claude Code and Cursor) to tools,
agents and flows that you define. It does not impose a way of working: it gives
you fast search, clean handoffs between agents, versions and evals.

> Early development. See [ROADMAP.md](ROADMAP.md) for what exists and what is next.

## How it works

Staffetta never talks to a model directly. It starts a CLI, which reasons and
calls tools, then collects the result and passes it to the next step. You keep
the login and the models you already have.

Everything you configure lives in a `.staffetta/` folder at the root of your
project, as plain text files. Commit it to share it with your team. What is only
yours goes in [your own folder](#yours-and-the-teams).

## Trying it

You need Rust, and Claude Code (`claude`) or Cursor (`cursor-agent`) installed
and signed in.

    cargo install --path crates/cli
    cd your-project
    staffetta init
    staffetta

That opens the chat with the orchestrator, described [below](#the-interface).
The same things work as single commands, useful in scripts:

    staffetta models
    staffetta models claude/opus
    staffetta run -m claude/haiku -o effort=low "What does this project do?" -t files,read,search
    staffetta runs
    staffetta log

`-t` names the tools the agent may use, and it gets no others. Staffetta has four
that work the same with every CLI:

- `files` lists the files of the project;
- `read` shows part of a file;
- `search` looks for text, as fast as ripgrep and with short answers;
- `knowledge` reads the notes you keep in `.staffetta/knowledge/`.

They only read, never leave the project, skip what git ignores, and hide the
passwords and keys they recognise.

Any other name is a built-in tool of the CLI. For Claude Code they are the likes
of `Read` and `Bash`. For Cursor they are `edit`, `delete`, `move`, `execute` and
`fetch`, while its own reading is always allowed.

## The interface

You write to the orchestrator, an agent like the others in
`.staffetta/agents/orchestrator/`: edit it to change how it works. It runs your
other agents, and you see what each of them does while it happens.

- `/agents` lists the agents, with their prompts and any mistake in them. `n`
  creates one and `m` changes its model.
- `/model explorer 2-select` chooses the model and options of one prompt. The
  lists come from each system, and the choice is written in the prompt's file.
  `+` adds or removes an alternative, for who does not have the first one.
- `/flows` lists the flows, and `/flow fix the dates are wrong` runs the flow `fix`.
- `/eval explorer v3 v4` compares two versions of an agent on its cases, after
  saying how many model calls that takes.
- `ctrl+o` opens the full answer an agent handed over.
- `esc` interrupts, and what you write in the meantime is sent afterwards.

When an agent asks for permission or a flow has a question, the question appears above the footer.

Each message starts the orchestrator again with the conversation so far, up to
about 60 KB. That is what lets you change its model, or even its system, in the
middle of a conversation. The price is that long conversations cost more tokens.

## Agents

An agent is a folder with one or more prompts, which run in order. The model is
chosen for each prompt, so one agent can use Cursor for a step and Claude for the
next.

    .staffetta/agents/explorer/
      agent.toml
      1-search.md
      2-select.md

`agent.toml` holds what every prompt shares. Only `description` is required:

    description = "Finds the files a request needs"
    tools = ["files", "search", "read"]
    knowledge = ["naming"]

`knowledge` names notes that every prompt starts with. A prompt is its text, with
settings on top if it needs them:

    +++
    model = "claude/opus"
    options = { effort = "high" }
    +++
    From the files handed over, keep only those to change and explain why.

A prompt can also have `tools` of its own, for the built-in ones of its CLI. The
text replaces the standard instructions of Claude Code, and is added to those of
Cursor.

Each prompt is a separate run. The first receives your request; the others
receive your request and the answer of the prompt before, not the conversation.

    staffetta check
    staffetta try explorer "Dates in the CSV export are wrong"
    staffetta try explorer --only 1-search "Dates in the CSV export are wrong"

`staffetta check` finds missing notes, models and options that do not exist, and
other mistakes, without running any model.

### Which model runs

A prompt can list several models, best first, with their options:

    models = ["claude/opus+effort=high", "cursor/auto"]

The first one that you have is used. That way a team can share an agent even if
some use Claude Code and others Cursor. If you have none of them, or are not
signed in where they are, the prompt runs on the default model of a system that
you can use, and you are told. `not evaluated` means that nobody has tried this
prompt on that model yet: `staffetta eval explorer now` does.

## Yours and the team's

There are two folders with the same content:

- `.staffetta/` in the project, which you commit and share;
- `~/.staffetta/` in your home, for what you want in every project. Create it with
  `staffetta init --personal`, or keep it elsewhere and set `STAFFETTA_HOME`.

If both have an agent, a flow, a tool, a note or a system with the same name, the
one of the project is used, so that everybody in a team runs the same thing.
`staffetta check`, `/agents` and `/flows` say which ones are personal and which
hide a personal one. Versions and evals stay next to their agent.

Your own `staffetta.toml` can declare the systems that a project leaves out.
Programs always start at the root of the project, so personal flows and tools
need the full path of theirs.

## Flows

A flow is a file in `.staffetta/flows/`. The simplest is a list of agents, each
receiving the request and the answer of the one before:

    # .staffetta/flows/fix.toml
    description = "Finds what is wrong, plans and fixes it"

    [[steps]]
    agent = "explorer"

    [[steps]]
    agent = "planner"

    [[steps]]
    agent = "coder"
    ask = "Go on with this plan?"

`ask` is a question for you before the step. A no ends the flow. Run it with
`staffetta flow fix "the dates are wrong"`, from the interface, or let the
orchestrator do it: it needs the tool `run_flow`.

When a list is not enough, a flow can be your own program, in any language:

    description = "Asks two agents and compares them"
    command = ["python3", ".staffetta/flows/compare.py"]

It talks with Staffetta in JSON, one message per line. It reads:

    {"type": "start", "request": "…"}
    {"type": "answer", "id": 1, "ok": true, "text": "…"}

and it writes:

    {"type": "run", "id": 1, "agent": "explorer", "request": "…"}
    {"type": "ask", "id": 2, "question": "Go on?"}
    {"type": "say", "text": "shown to the user"}
    {"type": "done", "text": "the answer of the flow"}

It can run several agents at the same time: the `id` is yours, and tells the
answers apart. For a question, `ok` is the user's yes or no. Flush after each
line, and use standard error for anything that is not a message. There is a
complete example [in Rust](crates/runner/examples/flow.rs).

## Your tools

Any program can be a tool. Describe it in `.staffetta/tools/`:

    # .staffetta/tools/issues.toml
    description = "Finds issues in our tracker"
    command = ["python3", ".staffetta/tools/issues.py"]
    read_only = true        # false if left out
    timeout_seconds = 60

    [parameters.query]
    description = "Words to look for"

    [parameters.limit]
    type = "integer"        # string, integer, number or boolean
    description = "How many at most"
    required = false

Then add `issues` to the tools of an agent. The program starts at the root of the
project, receives the arguments as one line of JSON on standard input, and what
it prints is the answer. If it fails, the agent reads its errors.

Flows and tools run with your permissions, like any script. Read them before you
use a `.staffetta` folder written by somebody else.

## Versions and evals

A version is a numbered copy of an agent, in `.staffetta/versions/`:

    staffetta version save explorer
    staffetta version diff explorer v1
    staffetta version restore explorer v1

Restoring saves what was there first, so nothing is lost. A version holds the
settings and prompts of the agent, not the notes and tools it shares with others.

To know whether a change made an agent better, write cases for it. A case is a
request and what makes the answer good:

    # .staffetta/evals/explorer/dates.toml
    request = "Dates in the CSV export are wrong outside Italy"

    [expect]
    contains = ["src/dates.rs"]
    lacks = ["src/lib.rs"]
    # matches = '^src/\S+$'
    # command = ["python3", ".staffetta/evals/check.py"]

`matches` is a regular expression. `command` is a program that receives the answer
on standard input and succeeds if it is good. All that you write has to hold.

    staffetta eval explorer                          # the last two versions
    staffetta eval explorer v1 now --times 3
    staffetta eval explorer v2 v2+cursor/auto        # the same on another system
    staffetta eval explorer v2 v2+effort=high

It says how many model calls it takes and asks before starting. The agent as it is
now is saved as a version first, so every result can be traced to what produced
it. Results are kept in `.staffetta/evals/explorer/results/`.

The last score of each prompt on each model is kept in
`.staffetta/evals/explorer/evaluated.json`: commit it, so your team sees it too. It
holds for that text on that model only: change the prompt, its notes, its tools or
the model, and it counts as not evaluated again. Running only some of the cases
does not change it. An agent with several prompts is judged by its last answer, so
they all get the same score.

Models do not always answer the same way: use `--times` before trusting a small
difference.

Permissions are denied during an eval, because nobody is watching each run. Tools
that can write still do: cases then run one at a time, on your real files.

`staffetta log ID --full` shows all that each prompt of a run received, did and
answered, with its time and tokens.

## Models

`staffetta models` asks each CLI which models your account has, and which
options each one takes. The answers are kept for a day, or until the CLI is
updated; `--refresh` asks again. A run with a model or an option that does not
exist stops before it starts.
