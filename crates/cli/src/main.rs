use clap::Parser;

/// A bare harness for coding agents, in your terminal.
#[derive(Parser)]
#[command(version)]
struct Cli {}

fn main() {
    Cli::parse();
}
