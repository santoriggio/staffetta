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
    staffetta models
    staffetta models claude/opus
    staffetta run -m claude/haiku -o effort=low "What does this project do?" -t Read,Glob
    staffetta runs
    staffetta log

`-t` names the built-in tools the agent may use, by the CLI's own names. For
Claude Code they are the likes of `Read` and `Bash`. For Cursor they are `edit`,
`delete`, `move`, `execute` and `fetch`, while reading is always allowed.

`staffetta models` asks each CLI which models your account has, and which
options each one takes. The answers are kept for a day, or until the CLI is
updated; `--refresh` asks again. A run with a model or an option that does not
exist stops before it starts.
