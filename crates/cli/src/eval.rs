//! `staffetta eval`: versions of an agent on the same cases.

use std::io::{self, IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{Error, Result, bail};
use staffetta_runner::{Cell, Harness, Variant, describe_usage};

#[derive(clap::Args)]
pub struct Args {
    /// Name of the agent
    agent: String,
    /// What to compare: v3, now, claude/opus, effort=low, or some joined by +.
    /// The last two versions if left out
    variants: Vec<Variant>,
    /// Run only this case. Can be repeated
    #[arg(short, long = "case", value_name = "CASE")]
    cases: Vec<String>,
    /// How many times to run each case
    #[arg(short, long, default_value_t = 1)]
    times: usize,
    /// Do not ask before starting
    #[arg(short, long)]
    yes: bool,
}

pub async fn run(harness: &Harness, args: Args) -> Result<ExitCode> {
    let plan = harness
        .plan_eval(&args.agent, args.variants, args.cases, args.times)
        .await
        .map_err(|problems| Error::msg(problems.join("\n")))?;
    for warning in &plan.warnings {
        eprintln!("{warning}");
    }
    let cases: Vec<_> = plan.cases.iter().map(|case| case.name.clone()).collect();
    let variants: Vec<_> = plan.variants.iter().map(|(v, _)| v.to_string()).collect();
    let times = plan.times;
    eprintln!("{}: {} model calls", variants.join(", "), plan.calls());
    if plan.can_write {
        eprintln!("Some of its tools may change the project, so the cases run one at a time.");
    }
    if !args.yes && !confirmed()? {
        return Ok(ExitCode::FAILURE);
    }
    let mut running = harness.run_eval(plan);
    let mut cells: Vec<Cell> = Vec::new();
    loop {
        let cell = tokio::select! {
            cell = running.next() => match cell {
                Some(cell) => cell.map_err(Error::msg)?,
                None => break,
            },
            _ = tokio::signal::ctrl_c() => bail!("interrupted: the results are not kept"),
        };
        let word = if cell.passed() { "pass" } else { "fail" };
        let run = cell.run.as_deref().unwrap_or("-");
        eprintln!(
            "{word}  {}  {}  {:.0}s  {run}",
            cell.case, cell.variant, cell.seconds
        );
        for wrong in &cell.wrong {
            eprintln!("      {}", wrong.replace('\n', "\n      "));
        }
        cells.push(cell);
    }
    eprintln!();
    let score = |case: Option<&str>, variant: &str| {
        let of_these = cells
            .iter()
            .filter(|cell| cell.variant == variant && case.is_none_or(|case| cell.case == case));
        let passed = of_these.clone().filter(|cell| cell.passed()).count();
        format!("{passed}/{}", of_these.count())
    };
    let width = cases.iter().map(String::len).max().unwrap_or(0).max(5);
    let column = variants.iter().map(String::len).max().unwrap_or(0).max(5);
    let row = |name: &str, values: Vec<String>| {
        let values: String = values.iter().map(|v| format!("  {v:<column$}")).collect();
        println!("{}", format!("{name:<width$}{values}").trim_end());
    };
    row("case", variants.clone());
    for case in &cases {
        let word = |variant: &String| match score(Some(case), variant).as_str() {
            "1/1" if times == 1 => "pass".to_owned(),
            "0/1" if times == 1 => "fail".to_owned(),
            score => score.to_owned(),
        };
        row(case, variants.iter().map(word).collect());
    }
    row("total", variants.iter().map(|v| score(None, v)).collect());
    for variant in &variants {
        let (seconds, usage) = staffetta_runner::totals(&cells, variant);
        let usage = match describe_usage(&usage) {
            usage if usage.is_empty() => "tokens not reported by the system".to_owned(),
            usage => usage,
        };
        println!("{variant}: {seconds:.0}s, {usage}");
    }
    Ok(if cells.iter().all(Cell::passed) {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn confirmed() -> Result<bool> {
    if !io::stdin().is_terminal() {
        bail!("nobody is here to confirm: use --yes");
    }
    eprint!("Go on? [y/N] ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(matches!(
        line.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}
