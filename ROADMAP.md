# Roadmap

A task is done when it works on macOS and its automated tests pass on macOS,
Linux and Windows.

## Git flow

- `main` always works.
- One branch per epic, created from `main` when work on it starts. One branch
  per task, created from its epic.
- A task returns to its epic as a single commit. A finished epic goes into
  `main` with one merge commit.
- One epic open at a time. Branches are deleted after merging.

## Portability rules

- Paths, home folder and config locations come from libraries, never by hand.
- Programs start as a program plus arguments, never through a shell.
- Stopping a run stops the whole process tree, with one implementation per
  system behind the same interface.
- Terminal keys and colors go through a cross-platform library.

## Epic 0: Checks before building

- [x] 0.1 Confirm Claude Code uses the subscription when another program starts it
- [x] 0.2 Capture the model and option list from Claude Code
- [x] 0.3 Check that Claude Code accepts our tool server and our instructions
- [x] 0.4 Check how Claude Code forwards permission requests
- [x] 0.5 Write down the findings

## Epic 1: Foundations

- [x] 1.1 Rust workspace with separate core, adapters, tools and TUI
- [x] 1.2 Continuous integration on macOS, Linux and Windows
- [x] 1.3 Load and validate the `.staffetta` folder, with clear errors
- [x] 1.4 Cross-platform process launcher: environment cleanup, streaming output, stop
- [x] 1.5 Local run log

## Epic 2: Claude adapter

- [x] 2.1 Common adapter interface: start, stream, result, errors, usage
- [x] 2.2 Run one prompt with Claude Code using your subscription
- [x] 2.3 Instructions, built-in tool choice and tool server for a single run
- [x] 2.4 Command line to run one prompt and see its log

## Epic 3: Cursor adapter

- [x] 3.0 Repeat the epic 0 checks on the Cursor CLIs and choose the adapter
- [x] 3.1 Connect over ACP or the headless mode, as decided in 3.0
- [x] 3.2 Instructions, built-in tool limits and tool server
- [x] 3.3 Same tests as the Claude adapter
- [x] 3.4 Leave the user's Cursor settings alone

## Epic 4: Model catalog

- [x] 4.1 Generic shape for models and options
- [x] 4.2 Ask each system for its list
- [x] 4.3 Local cache and refresh
- [x] 4.4 Check saved models and options before a run
- [x] 4.5 Manual entry when a system cannot answer

## Epic 5: Tool server and search

- [x] 5.1 MCP server with per-agent tool permissions
- [x] 5.2 `files` and `read`, with secret removal
- [x] 5.3 `search` built on the ripgrep libraries, with short grouped results
- [x] 5.4 `knowledge` over shared notes and rules
- [x] 5.5 Benchmark on a large repository

## Epic 6: Agents and runner

- [x] 6.1 Agent folder: description, tools, knowledge, ordered prompts
- [x] 6.2 Model and options per prompt
- [x] 6.3 Run prompts in sequence with handoffs
- [x] 6.4 Check and Try commands

## Epic 7: TUI and orchestrator

- [x] 7.1 Chat screen with the teal theme
- [x] 7.2 Live agent activity and full handoffs
- [x] 7.3 Minimal orchestrator you can edit
- [x] 7.4 `/agents` screen and `/model` picker with options
- [x] 7.5 Approvals and interruption

## Epic 8: Flows and your tools

- [x] 8.1 Flows as a list of steps with approvals
- [x] 8.2 Flows as your own program
- [x] 8.3 Your tools: any program with JSON in and out
- [x] 8.4 Orchestrator lists and starts flows, `/flows`

## Epic 9: Versions and evals

- [x] 9.1 Numbered versions, differences and rollback
- [x] 9.2 Eval cases and runs, with the number of calls shown first
- [x] 9.3 Compare versions, models, options or systems with `/eval`
- [x] 9.4 Inspect: what an agent received and did, tokens and time

## Epic 10: Shared configuration

- [x] 10.1 A personal folder next to the one of the project, which wins
- [x] 10.2 Several models for each prompt, best first
- [x] 10.3 Evals that count for one prompt on one model
- [x] 10.4 Fall back to another model, and say when it is not evaluated

## Epic 11: Windows and Linux

- [ ] 11.1 Manual test of every screen and flow on both
- [ ] 11.2 Fix differences in terminals, paths and process handling
- [ ] 11.3 Installable builds for the three systems

## Later

RAG, ready-made flows, instruction suggestions and our own edit tool.
