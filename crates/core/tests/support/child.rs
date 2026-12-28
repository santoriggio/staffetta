//! A small program the launcher tests start in place of a real CLI.

use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use std::{env, process, thread};

// Leaving the grandchild behind is what these tests are about.
#[allow(clippy::zombie_processes)]
fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    match args[0].as_str() {
        // Repeats standard input until it is closed.
        "echo" => {
            for line in io::stdin().lock().lines() {
                println!("{}", line.unwrap());
            }
        }
        "args" => args[1..].iter().for_each(|a| println!("{a}")),
        "env" => println!("{}", env::var(&args[1]).unwrap_or("<unset>".into())),
        "fail" => {
            // More than a pipe holds, to prove nobody blocks on it.
            for _ in 0..20_000 {
                eprintln!("noise noise noise");
            }
            eprintln!("the real reason");
            process::exit(3);
        }
        // Starts another process that keeps writing to a file.
        "tree" => {
            let mut beat = Command::new(env::current_exe().unwrap());
            beat.args(["beat", &args[1]]);
            #[cfg(unix)]
            if args.get(2).map(String::as_str) == Some("own-group") {
                std::os::unix::process::CommandExt::process_group(&mut beat, 0);
            }
            beat.spawn().unwrap();
            println!("ready");
            if args.get(2).map(String::as_str) != Some("leave") {
                thread::sleep(Duration::from_secs(60));
            }
            // Leave only once the grandchild is at work.
            while !Path::new(&args[1]).exists() {
                thread::sleep(Duration::from_millis(10));
            }
        }
        "beat" => {
            for _ in 0..3000 {
                let mut file = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&args[1])
                    .unwrap();
                file.write_all(b".").unwrap();
                thread::sleep(Duration::from_millis(20));
            }
        }
        other => panic!("unknown mode {other}"),
    }
}
