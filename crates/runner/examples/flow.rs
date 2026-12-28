//! A flow written as a program: two agents at the same time, then a question.
//!
//! It is in Rust so that the tests can run it everywhere. Any language does.

use std::io::{self, BufRead, Lines, StdinLock};

use serde_json::{Value, json};

fn read(input: &mut Lines<StdinLock>) -> Value {
    let line = input.next().expect("Staffetta is there").unwrap();
    serde_json::from_str(&line).unwrap()
}

fn main() {
    let mut input = io::stdin().lock().lines();
    let start = read(&mut input);
    if start["request"] == "crash" {
        eprintln!("something went wrong");
        std::process::exit(1);
    }
    println!("{}", json!({"type": "say", "text": "Asking both"}));
    for agent in ["first", "second"] {
        let request = &start["request"];
        println!(
            "{}",
            json!({"type": "run", "id": agent, "agent": agent, "request": request})
        );
    }
    // Answers come in any order, so each says which question it is for.
    let mut answers = [read(&mut input), read(&mut input)];
    answers.sort_by_key(|answer| answer["id"].to_string());
    println!(
        "{}",
        json!({"type": "ask", "id": 3, "question": "Is it good?"})
    );
    let good = read(&mut input)["ok"] == true;
    let text = format!("{} + {}, {good}", answers[0]["text"], answers[1]["text"]);
    println!("{}", json!({"type": "done", "text": text}));
}
