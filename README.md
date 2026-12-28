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
project, as plain text files. Commit it if you want to share it.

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
- `ctrl+o` opens the full answer an agent handed over.
- `esc` interrupts, and what you write in the meantime is sent afterwards.

When an agent asks for permission, the question appears above the footer.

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

## Models

`staffetta models` asks each CLI which models your account has, and which
options each one takes. The answers are kept for a day, or until the CLI is
updated; `--refresh` asks again. A run with a model or an option that does not
exist stops before it starts.
