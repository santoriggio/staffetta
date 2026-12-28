//! Drawing. Everything shown here is decided in [`App`].

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};

use staffetta_core::agent::ModelUse;
use staffetta_core::flow::Plan;
use staffetta_core::project::{Found, Level};
use staffetta_runner::{describe_score, describe_usage, totals};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, Flows, Reader, Screen};
use crate::evals::State;
use crate::picker::{Loaded, Picker};
use crate::text::{clean, markdown, wrap};
use crate::theme::{BOLD, Theme};

const MAX_INPUT_ROWS: usize = 8;
const MAX_QUESTION_ROWS: usize = 12;
const MARGIN: u16 = 1;

pub fn draw(app: &mut App, theme: &Theme, frame: &mut Frame) {
    let area = frame.area();
    if area.width < 20 || area.height < 8 {
        frame.render_widget("Too small", area);
        return;
    }
    let area = Rect {
        x: area.x + MARGIN,
        width: area.width - 2 * MARGIN,
        ..area
    };
    if !app.permissions.is_empty() {
        // Half of the screen, without the two answers.
        let rows = usize::from(area.height / 2) - 2;
        let lines = question_lines(app, area.width, rows.min(MAX_QUESTION_ROWS), theme);
        let [content, asked, footer] = split(area, lines.len());
        draw_chat(app, theme, frame, content);
        frame.render_widget(Paragraph::new(lines).block(boxed(theme.accent)), asked);
        draw_footer(
            "↑↓ select  ·  enter confirm  ·  esc interrupt",
            theme,
            frame,
            footer,
        );
        return;
    }
    match &mut app.screen {
        Screen::Chat => draw_main(app, theme, frame, area),
        Screen::Agents => draw_agents(app, theme, frame, area),
        Screen::Eval => draw_eval(app, theme, frame, area),
        Screen::Flows(flows) => draw_flows(flows, theme, frame, area),
        Screen::Picker(picker) => draw_picker(picker, theme, frame, area),
        Screen::Reader(reader) => draw_reader(reader, theme, frame, area),
    }
}

/// Content above, a box for `rows` lines, and the footer.
fn split(area: Rect, rows: usize) -> [Rect; 3] {
    let rows = u16::try_from(rows).unwrap_or(u16::MAX).min(area.height / 2);
    Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(rows + 2),
        Constraint::Length(1),
    ])
    .areas(area)
}

fn boxed(style: ratatui::style::Style) -> Block<'static> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(style)
        .padding(Padding::horizontal(1))
}

fn draw_footer(keys: &str, theme: &Theme, frame: &mut Frame, area: Rect) {
    frame.render_widget(Line::styled(format!(" {keys}"), theme.dim), area);
}

/// The question, as much of it as fits in `rows`, and the answers.
fn question_lines(app: &mut App, width: u16, rows: usize, theme: &Theme) -> Vec<Line<'static>> {
    let question = app.permissions.front().map(|asked| clean(&asked.question));
    let question = question.unwrap_or_default();
    let mut lines: Vec<_> = question
        .lines()
        .enumerate()
        .flat_map(|(at, line)| {
            let style = if at == 0 { BOLD } else { theme.dim };
            let line = Line::styled(line.to_owned(), style);
            wrap(line, usize::from(width) - 4, 0)
        })
        .collect();
    // Never let something be approved that looks complete and is not.
    if lines.len() > rows {
        let shown = rows.saturating_sub(1).max(1);
        let most = lines.len() - shown;
        app.question_scroll = app.question_scroll.min(most);
        let left = most - app.question_scroll;
        lines = lines.split_off(app.question_scroll);
        lines.truncate(shown);
        let hint = format!("… {left} more lines below: page up and page down to read all");
        lines.push(Line::styled(hint, theme.error));
    }
    for (text, selected) in [("1. Yes", app.allow), ("2. No", !app.allow)] {
        lines.push(choice(text, selected, theme));
    }
    lines
}

fn choice(text: &str, selected: bool, theme: &Theme) -> Line<'static> {
    if selected {
        Line::styled(format!("❯ {text}"), theme.accent)
    } else {
        Line::raw(format!("  {text}"))
    }
}

fn draw_main(app: &mut App, theme: &Theme, frame: &mut Frame, area: Rect) {
    let width = usize::from(area.width).saturating_sub(6);
    let (rows, (row, column)) = app.input.rows(width);
    let suggestions = app.suggestions();
    let shown = rows.len().clamp(1, MAX_INPUT_ROWS);
    // Keeps the row with the cursor in view.
    let first = (row + 1).saturating_sub(shown);
    let extra = u16::try_from(suggestions.len()).unwrap_or(0);
    let [content, input, footer] = split(
        Rect {
            height: area.height.saturating_sub(extra),
            ..area
        },
        shown,
    );
    draw_chat(app, theme, frame, content);

    let lines: Vec<_> = if app.input.text().is_empty() {
        let hint = "Message the orchestrator…";
        vec![Line::styled(format!("> {hint}"), theme.dim)]
    } else {
        rows.into_iter()
            .enumerate()
            .skip(first)
            .take(shown)
            .map(|(at, text)| {
                let mark = if at == 0 { "> " } else { "  " };
                Line::from(vec![Span::styled(mark, theme.dim), Span::raw(clean(&text))])
            })
            .collect()
    };
    frame.render_widget(Paragraph::new(lines).block(boxed(theme.border)), input);
    let offset = |at: usize| u16::try_from(at).unwrap_or(u16::MAX);
    frame.set_cursor_position(Position::new(
        input.x + 4 + offset(column),
        input.y + 1 + offset(row - first),
    ));

    let keys = if app.quit_asked() {
        "ctrl+c again to leave"
    } else if app.working_since.is_some() {
        "/agents  /flows  /eval  /model  ·  esc to interrupt"
    } else {
        "/agents  /flows  /eval  /model  /help"
    };
    draw_footer(keys, theme, frame, footer);
    for (at, (name, what)) in suggestions.iter().enumerate() {
        let line = Line::from(vec![
            Span::styled(format!(" {name:<10}"), theme.accent),
            Span::styled(*what, theme.dim),
        ]);
        let row = Rect {
            y: footer.y + 1 + offset(at),
            ..footer
        };
        frame.render_widget(line, row);
    }
}

fn header(app: &App, theme: &Theme) -> Vec<Line<'static>> {
    let model = app
        .agent(staffetta_core::project::ORCHESTRATOR)
        .map_or("has problems: see /agents".to_owned(), |agent| {
            App::models_of(agent).replacen("1 · ", "", 1)
        });
    let rows = [
        vec![
            Span::styled("✻ ", theme.accent),
            Span::styled("Staffetta", BOLD),
            Span::styled(format!("   {}", app.project), theme.dim),
        ],
        vec![Span::styled(format!("orchestrator · {model}"), theme.dim)],
    ];
    let width = rows.iter().map(|row| Line::from(row.clone()).width()).max();
    let width = width.unwrap_or(0).max(40);
    let line = "─".repeat(width + 2);
    let mut lines = vec![Line::styled(format!("╭{line}╮"), theme.accent)];
    for row in rows {
        let space = " ".repeat(width - Line::from(row.clone()).width());
        let mut spans = vec![Span::styled("│ ", theme.accent)];
        spans.extend(row);
        spans.push(Span::styled(format!("{space} │"), theme.accent));
        lines.push(Line::from(spans));
    }
    lines.push(Line::styled(format!("╰{line}╯"), theme.accent));
    lines.push(Line::default());
    lines
}

fn draw_chat(app: &mut App, theme: &Theme, frame: &mut Frame, area: Rect) {
    let mut lines = header(app, theme);
    if app.chat.is_empty() {
        lines.push(Line::styled(
            "Ask something about the project, or type / to see the commands.",
            theme.dim,
        ));
    }
    lines.extend(app.chat.lines(usize::from(area.width), theme));
    if let Some(since) = app.working_since {
        let seconds = since.elapsed().as_secs();
        let text = if app.permissions.is_empty() {
            format!("Working… {seconds}s")
        } else {
            "Waiting for your answer".to_owned()
        };
        lines.push(Line::default());
        lines.push(Line::from(vec![
            Span::styled("✻ ", theme.accent),
            Span::styled(text, theme.dim),
        ]));
    }
    if let Some(waiting) = app.waiting() {
        lines.push(Line::styled(format!("  {waiting}"), theme.dim));
    }
    let height = usize::from(area.height);
    let most = lines.len().saturating_sub(height);
    app.scroll = app.scroll.min(most);
    let first = most - app.scroll;
    let visible: Vec<_> = lines.into_iter().skip(first).take(height).collect();
    frame.render_widget(Paragraph::new(visible), area);
}

fn draw_agents(app: &App, theme: &Theme, frame: &mut Frame, area: Rect) {
    let agents = &app.agents;
    let mut lines = vec![
        Line::styled("Agents", BOLD),
        Line::styled(
            format!("  {:<20}{:<36}{}", "name", "prompts · model", "version"),
            theme.dim,
        ),
    ];
    for (at, (name, agent)) in agents.list.iter().enumerate() {
        let text = match agent {
            Ok(agent) => {
                let version = match app.versions.get(name) {
                    None => "not saved".to_owned(),
                    Some((number, false)) => format!("v{number}"),
                    Some((number, true)) => format!("v{number}, changed"),
                };
                let origin = match agents.origins.get(name) {
                    Some(found) if found.level == Level::Personal => " · personal",
                    _ => "",
                };
                format!("{name:<20}{:<36}{version}{origin}", App::models_of(agent))
            }
            Err(_) => format!("{name:<20}has problems"),
        };
        lines.push(choice(&text, at == agents.selected, theme));
    }
    let mut details = Vec::new();
    if let Some(name) = &agents.new_name {
        details.push(Line::styled("New agent", BOLD));
        details.push(Line::from(vec![
            Span::styled("name        ", theme.dim),
            Span::raw(name.text().to_owned()),
            Span::styled("▏", theme.accent),
        ]));
        if let Some(error) = &agents.error {
            details.push(Line::styled(error.clone(), theme.error));
        }
    } else if let Some((name, agent)) = agents.list.get(agents.selected) {
        details.push(Line::from(vec![
            Span::styled(name.clone(), BOLD),
            Span::styled(
                place(agents.origins.get(name), &format!("agents/{name}/")),
                theme.dim,
            ),
        ]));
        match agent {
            Err(problems) => {
                for line in problems.iter().flat_map(|problem| problem.lines()) {
                    details.push(Line::styled(clean(line), theme.error));
                }
            }
            Ok(agent) => {
                let pair = |label: &str, value: String| {
                    let label = Span::styled(format!("{label:<12}"), theme.dim);
                    Line::from(vec![label, Span::raw(value)])
                };
                details.push(Line::raw(clean(&agent.description)));
                details.push(pair("tools", agent.tools.join(", ")));
                if !agent.knowledge.is_empty() {
                    details.push(pair("knowledge", agent.knowledge.join(", ")));
                }
                let scores = agents.scores.get(name).into_iter().flatten();
                for (prompt, models) in agent.prompts.iter().zip(scores) {
                    for (at, (model, score)) in models.iter().enumerate() {
                        let label = if at == 0 { &prompt.name } else { "" };
                        let mut line = pair(label, model.to_string());
                        let score = describe_score(*score);
                        line.push_span(Span::styled(format!("  {score}"), theme.dim));
                        details.push(line);
                    }
                }
            }
        }
    }
    let width = usize::from(area.width) - 4;
    let details: Vec<_> = details
        .into_iter()
        .flat_map(|line| wrap(line, width, 12))
        .collect();
    let [list, detail, footer] = split(area, details.len());
    let first = (agents.selected + 3).saturating_sub(usize::from(list.height));
    let visible: Vec<_> = lines.into_iter().skip(first).collect();
    frame.render_widget(Paragraph::new(visible), list);
    frame.render_widget(Paragraph::new(details).block(boxed(theme.border)), detail);
    let keys = if agents.new_name.is_some() {
        "enter create  ·  esc cancel"
    } else {
        "↑↓ select  ·  enter open  ·  m model  ·  s save version  ·  d changes  ·  n new  ·  esc"
    };
    draw_footer(keys, theme, frame, footer);
}

/// Where something is written, and whether that hides something else.
fn place(found: Option<&Found>, file: &str) -> String {
    match found {
        Some(found) if found.level == Level::Personal => {
            format!("  personal · {file}")
        }
        Some(found) if found.hides_personal => {
            format!("  .staffetta/{file} · used instead of your personal one")
        }
        _ => format!("  .staffetta/{file}"),
    }
}

fn draw_flows(flows: &Flows, theme: &Theme, frame: &mut Frame, area: Rect) {
    let mut lines = vec![Line::styled("Flows", BOLD)];
    if flows.list.is_empty() {
        let hint = "There are none yet. Write one in .staffetta/flows/: the README shows how.";
        lines.push(Line::styled(hint, theme.dim));
    }
    for (at, (name, flow)) in flows.list.iter().enumerate() {
        let kind = match flow.as_ref().map(|flow| &flow.plan) {
            Ok(Plan::Steps(steps)) if steps.len() == 1 => "1 step".to_owned(),
            Ok(Plan::Steps(steps)) => format!("{} steps", steps.len()),
            Ok(Plan::Program(_)) => "program".to_owned(),
            Err(_) => "has problems".to_owned(),
        };
        lines.push(choice(
            &format!("{name:<20}{kind}"),
            at == flows.selected,
            theme,
        ));
    }
    let mut details = Vec::new();
    if let Some((name, flow)) = flows.list.get(flows.selected) {
        details.push(Line::from(vec![
            Span::styled(name.clone(), BOLD),
            Span::styled(
                place(flows.origins.get(name), &format!("flows/{name}.toml")),
                theme.dim,
            ),
        ]));
        match flow {
            Err(problems) => {
                for line in problems.iter().flat_map(|problem| problem.lines()) {
                    details.push(Line::styled(clean(line), theme.error));
                }
            }
            Ok(flow) => {
                details.push(Line::raw(clean(&flow.description)));
                match &flow.plan {
                    Plan::Program(command) => {
                        details.push(Line::styled(clean(&command.join(" ")), theme.dim));
                    }
                    Plan::Steps(steps) => {
                        for (at, step) in steps.iter().enumerate() {
                            let ask = step.ask.as_ref();
                            let ask = ask.map(|ask| format!("  asks first: {}", clean(ask)));
                            details.push(Line::from(vec![
                                Span::raw(format!("{}. {}", at + 1, step.agent)),
                                Span::styled(ask.unwrap_or_default(), theme.dim),
                            ]));
                        }
                    }
                }
            }
        }
    }
    let width = usize::from(area.width) - 4;
    let details: Vec<_> = details
        .into_iter()
        .flat_map(|line| wrap(line, width, 3))
        .collect();
    let [list, detail, footer] = split(area, details.len());
    let first = (flows.selected + 2).saturating_sub(usize::from(list.height));
    let visible: Vec<_> = lines.into_iter().skip(first).collect();
    frame.render_widget(Paragraph::new(visible), list);
    frame.render_widget(Paragraph::new(details).block(boxed(theme.border)), detail);
    let keys = "↑↓ select  ·  enter run  ·  esc back to chat";
    draw_footer(keys, theme, frame, footer);
}

fn draw_eval(app: &App, theme: &Theme, frame: &mut Frame, area: Rect) {
    let Some(eval) = &app.eval else {
        return;
    };
    let [body, footer] = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).areas(area);
    let count = |number: usize, what: &str| {
        let plural = if number == 1 { "" } else { "s" };
        format!("{number} {what}{plural}")
    };
    let cases = count(eval.cases.len(), "case");
    let variants = count(eval.variants.len(), "version");
    let total = eval.cases.len() * eval.variants.len() * eval.times;
    let title = match eval.state {
        State::Asking => format!("{}: {cases} on {variants}", eval.agent),
        State::Running => format!(
            "{}: running {cases} on {variants}, {} of {total} done",
            eval.agent,
            eval.cells.len()
        ),
        State::Done => format!("{}: {cases} on {variants}", eval.agent),
    };
    let mut lines = vec![Line::styled(title, BOLD), Line::default()];
    let names: Vec<_> = eval.variants.iter().map(ToString::to_string).collect();
    if eval.state == State::Asking {
        lines.push(Line::raw(names.join(", ")));
        let calls = count(eval.calls, "model call");
        lines.push(Line::raw(format!("This makes {calls}. Go on?")));
        if eval.can_write {
            let warning = "Some of its tools may change the project.";
            lines.push(Line::styled(warning, theme.error));
        }
        lines.push(Line::default());
        lines.push(choice("1. Yes", true, theme));
        lines.push(choice("2. No", false, theme));
        frame.render_widget(Paragraph::new(lines), body);
        draw_footer("enter start  ·  esc cancel", theme, frame, footer);
        return;
    }
    let column = names.iter().map(|name| name.width()).max().unwrap_or(0) + 2;
    let column = column.max(10);
    let case_width = eval.cases.iter().map(|case| case.width()).max();
    let case_width = case_width.unwrap_or(0).max(20) + 2;
    let header: String = names
        .iter()
        .map(|name| format!("{name:<column$}"))
        .collect();
    let header = format!("  {:<case_width$}{header}", "case");
    lines.push(Line::styled(header, theme.dim));
    let scores = |case: Option<&str>| {
        let spans = eval.variants.iter().map(|variant| {
            let (passed, all) = eval.score(case, variant);
            let (text, style) = match (passed, all) {
                (_, 0) => ("…".to_owned(), theme.dim),
                _ if case.is_none() => (format!("{passed} of {all}"), BOLD),
                _ if eval.times > 1 => (format!("{passed} of {all}"), Style::default()),
                (0, _) => ("fail".to_owned(), theme.error),
                _ => ("pass".to_owned(), theme.accent),
            };
            Span::styled(format!("{text:<column$}"), style)
        });
        spans.collect::<Vec<_>>()
    };
    for (at, case) in eval.cases.iter().enumerate() {
        let mut line = choice(&format!("{case:<case_width$}"), at == eval.selected, theme);
        // The color of the selection is only for the name.
        let style = std::mem::take(&mut line.style);
        line.spans.iter_mut().for_each(|span| span.style = style);
        line.spans.extend(scores(Some(case)));
        lines.push(line);
    }
    let mut line = Line::raw(format!("  {:<case_width$}", "total"));
    line.spans.extend(scores(None));
    lines.push(line);
    lines.push(Line::default());
    for name in &names {
        let (seconds, usage) = totals(&eval.cells, name);
        let text = format!("  {name}: {seconds:.0}s  {}", describe_usage(&usage));
        lines.push(Line::styled(text, theme.dim));
    }
    if let Some(remark) = eval.remark() {
        lines.push(Line::default());
        lines.extend(wrap(Line::raw(remark), usize::from(body.width), 0));
    }
    let first = (eval.selected + 4).saturating_sub(usize::from(body.height));
    let visible: Vec<_> = lines.into_iter().skip(first).collect();
    frame.render_widget(Paragraph::new(visible), body);
    let keys = if eval.state == State::Running {
        "enter open case  ·  d instruction diff  ·  x stop  ·  esc back, it goes on"
    } else {
        "enter open case  ·  d instruction diff  ·  esc back to chat"
    };
    draw_footer(keys, theme, frame, footer);
}

fn draw_picker(picker: &Picker, theme: &Theme, frame: &mut Frame, area: Rect) {
    let options = option_lines(picker, theme);
    let [mut list, detail, footer] = split(area, options.len());
    let mut top = vec![Line::styled(picker.title(), BOLD)];
    top.push(if picker.filter.text().is_empty() {
        let hint = "Lists come from each system. Type to search. Applies to this prompt only.";
        Line::styled(hint, theme.dim)
    } else {
        Line::from(vec![
            Span::styled("search: ", theme.dim),
            Span::raw(picker.filter.text().to_owned()),
            Span::styled("▏", theme.accent),
        ])
    });
    frame.render_widget(Paragraph::new(top), list);
    list.y += 2;
    list.height = list.height.saturating_sub(2);

    let matching = picker.matching();
    let mut lines = Vec::new();
    let mut selected_line = 0;
    let mut at = 0;
    for (system, models) in picker.systems() {
        lines.push(Line::default());
        lines.push(Line::styled(system.clone(), theme.group.patch(BOLD)));
        match models {
            Loaded::Loading => lines.push(Line::styled("  reading the list…", theme.dim)),
            Loaded::Failed(error) => {
                lines.push(Line::styled(format!("  {}", clean(error)), theme.error));
            }
            Loaded::Ready(_) => {
                let mut none = true;
                for (_, model) in matching.iter().filter(|(name, _)| name == system) {
                    let used = picker.models();
                    let place = used.iter().position(|ModelUse { choice, .. }| {
                        choice.system == *system && choice.model.as_deref() == Some(&model.id)
                    });
                    let mark = match place {
                        None => String::new(),
                        Some(_) if used.len() == 1 => "  ✔".to_owned(),
                        Some(at) => format!("  ✔ {}", at + 1),
                    };
                    let selected = at == picker.selected();
                    let mut line = choice(&format!("{:<26}", model.id), selected, theme);
                    line.push_span(Span::styled(format!("{}{mark}", model.name), theme.dim));
                    if selected {
                        selected_line = lines.len();
                    }
                    lines.push(line);
                    at += 1;
                    none = false;
                }
                if none {
                    lines.push(Line::styled("  no matches", theme.dim));
                }
            }
        }
    }
    let height = usize::from(list.height);
    let most = lines.len().saturating_sub(height);
    let first = selected_line.saturating_sub(height / 2).min(most);
    let visible: Vec<_> = lines.into_iter().skip(first).collect();
    frame.render_widget(Paragraph::new(visible), list);
    frame.render_widget(Paragraph::new(options).block(boxed(theme.border)), detail);
    let keys = match (picker.option(), picker.has_more_prompts()) {
        (Some(_), _) => "↑↓ select  ·  ←→ change  ·  enter confirm  ·  + alternative  ·  esc back",
        (None, true) => "↑↓ select  ·  enter choose  ·  + alternative  ·  tab next prompt  ·  esc",
        (None, false) => "↑↓ select  ·  enter choose  ·  + alternative  ·  esc close",
    };
    draw_footer(keys, theme, frame, footer);
}

fn option_lines(picker: &Picker, theme: &Theme) -> Vec<Line<'static>> {
    let Some(choice) = picker.selected_choice() else {
        return vec![Line::styled("No model selected", theme.dim)];
    };
    let title = Span::styled(format!("Options for {choice}"), BOLD);
    let options = match picker.options() {
        None | Some(Loaded::Loading) => {
            return vec![
                title.into(),
                Line::styled("reading the options…", theme.dim),
            ];
        }
        Some(Loaded::Failed(error)) => {
            return vec![title.into(), Line::styled(clean(&error), theme.error)];
        }
        Some(Loaded::Ready([])) => {
            return vec![title.into(), Line::styled("this model has none", theme.dim)];
        }
        Some(Loaded::Ready(options)) => options,
    };
    let mut lines = vec![title.into()];
    for (at, option) in options.iter().enumerate() {
        let mark = if picker.option() == Some(at) {
            "❯ "
        } else {
            "  "
        };
        let mut spans = vec![
            Span::styled(mark, theme.accent),
            Span::raw(format!("{:<18}", option.id)),
        ];
        let value = picker.value(option);
        if option.default.is_none() && value.is_none() {
            spans.push(Span::styled("[default]  ", theme.accent));
        }
        for known in &option.values {
            if value == Some(known.value.as_str()) {
                spans.push(Span::styled(format!("[{}]", known.value), theme.accent));
            } else {
                spans.push(Span::raw(known.value.clone()));
            }
            spans.push(Span::raw("  "));
        }
        lines.push(Line::from(spans));
    }
    lines
}

fn draw_reader(reader: &mut Reader, theme: &Theme, frame: &mut Frame, area: Rect) {
    let [title, body, footer] = Layout::vertical([
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
    ])
    .areas(area);
    frame.render_widget(
        Line::styled(reader.title.clone(), theme.accent.patch(BOLD)),
        title,
    );
    let width = usize::from(body.width);
    let lines: Vec<_> = markdown(&reader.text, theme)
        .into_iter()
        .flat_map(|line| wrap(line, width, 0))
        .collect();
    let most = lines.len().saturating_sub(usize::from(body.height));
    reader.scroll = reader.scroll.min(most);
    let visible: Vec<_> = lines.into_iter().skip(reader.scroll).collect();
    frame.render_widget(Paragraph::new(visible), body);
    let keys = if reader.handoff.is_some() {
        "↑↓ scroll  ·  ←→ other answers  ·  esc close"
    } else {
        "↑↓ scroll  ·  esc close"
    };
    draw_footer(keys, theme, frame, footer);
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use staffetta_core::agent;
    use staffetta_core::catalog::Model;
    use staffetta_core::project::ORCHESTRATOR;

    use super::*;

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|frame| draw(app, &Theme::new(true), frame))
            .unwrap();
        terminal.backend().to_string()
    }

    /// Every screen, at sizes that leave little room. Set `SHOW` to see them.
    #[test]
    fn every_screen_can_be_drawn_at_any_size() {
        let dir = tempfile::tempdir().unwrap();
        agent::create(dir.path(), ORCHESTRATOR).unwrap();
        let list = vec![
            ("broken".to_owned(), agent::load(dir.path(), "broken")),
            (
                ORCHESTRATOR.to_owned(),
                agent::load(dir.path(), ORCHESTRATOR),
            ),
        ];
        let mut app = App::new("~/shop".to_owned(), vec!["claude".to_owned()], list);
        let check = |app: &mut App, expected: &str| {
            for (width, height) in [(1, 1), (20, 8), (40, 10), (200, 60)] {
                screen(app, width, height);
            }
            let shown = screen(app, 80, 24);
            if std::env::var_os("SHOW").is_some() {
                println!("{shown}");
            }
            assert!(shown.contains(expected), "{expected} not in\n{shown}");
        };
        check(&mut app, "Message the orchestrator…");
        app.paste("/");
        check(&mut app, "/agents   See the agents");
        app.paste("agents");
        app.key(KeyEvent::from(KeyCode::Enter));
        check(&mut app, "❯ broken              has problems");
        app.key(KeyEvent::from(KeyCode::Down));
        check(&mut app, "tools       files, read, search");
        app.key(KeyEvent::from(KeyCode::Enter));
        check(&mut app, "Write here what the agent has to do.");
        app.key(KeyEvent::from(KeyCode::Esc));
        app.key(KeyEvent::from(KeyCode::Char('m')));
        check(&mut app, "reading the list…");
        let model = Model {
            id: "opus".to_owned(),
            name: "Opus".to_owned(),
            full_name: None,
            options: Some(Vec::new()),
        };
        app.models_loaded("claude", &Ok(vec![model]));
        check(&mut app, "❯ opus");
        app.permissions.push_back(crate::app::Permission {
            run: String::new(),
            id: String::new(),
            question: format!("Allow Bash?\n{}", "x\n".repeat(40)),
        });
        check(&mut app, "more lines below");
        check(&mut app, "❯ 1. Yes");
        app.permissions.clear();
        let mut eval = crate::evals::tests::eval();
        app.eval_planned(Ok(eval));
        check(&mut app, "❯ dates                 fail      pass");
        eval = crate::evals::tests::eval();
        eval.state = State::Asking;
        app.eval_planned(Ok(eval));
        check(&mut app, "This makes 4 model calls. Go on?");
    }
}
