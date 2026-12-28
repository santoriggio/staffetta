//! The tools as an agent sees them, through the protocol.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use staffetta_tools::{Custom, Host, Tool, Toolbox, Work, server};
use tempfile::TempDir;

struct Project {
    dir: TempDir,
}

impl Project {
    fn new(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        for (name, text) in files {
            let path = dir.path().join("project").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        Self { dir }
    }

    fn root(&self) -> std::path::PathBuf {
        self.dir.path().join("project")
    }

    fn talk(&self, tools: &[Tool], messages: &[Value]) -> Vec<Value> {
        let notes = self.root().join(".staffetta/knowledge");
        let toolbox = Toolbox::new(
            &self.root(),
            &[notes, self.dir.path().join("mine")],
            tools.to_vec(),
        )
        .unwrap();
        let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
        let mut output = Vec::new();
        server::serve(&toolbox, input.as_bytes(), &mut output).unwrap();
        String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn try_call(&self, name: &str, arguments: Value) -> Result<String, String> {
        let call = json!({"id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments}});
        let answer = &self.talk(&Tool::ALL, &[call])[0]["result"];
        let text = answer["content"][0]["text"].as_str().unwrap().to_owned();
        if answer["isError"] == true {
            Err(text)
        } else {
            Ok(text)
        }
    }

    fn call(&self, name: &str, arguments: Value) -> String {
        self.try_call(name, arguments).unwrap()
    }
}

#[test]
fn an_agent_sees_and_uses_only_its_tools() {
    let project = Project::new(&[("a.txt", "x")]);
    let answers = project.talk(
        &[Tool::Read],
        &[
            json!({"id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}}),
            json!({"method": "notifications/initialized"}),
            json!({"id": 2, "method": "tools/list"}),
            json!({"id": "c", "method": "tools/call", "params": {"name": "search", "arguments": {"pattern": "x"}}}),
            json!({"id": 4, "method": "something/new"}),
        ],
    );
    assert_eq!(answers.len(), 4);
    assert_eq!(answers[0]["result"]["protocolVersion"], "2025-11-25");
    let tools = answers[1]["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "read");
    assert_eq!(answers[2]["id"], "c");
    assert_eq!(answers[2]["result"]["isError"], true);
    assert_eq!(answers[3]["error"]["code"], -32601);
}

#[test]
fn files_leaves_out_what_git_ignores() {
    let project = Project::new(&[
        (".gitignore", "build/\n"),
        (".git/config", ""),
        (".github/ci.yml", ""),
        ("build/out.js", ""),
        ("src/main.rs", ""),
        ("src/deep/lib.rs", ""),
    ]);
    assert_eq!(
        project.call("files", json!({})),
        ".github/ci.yml\n.gitignore\nsrc/deep/lib.rs\nsrc/main.rs"
    );
    assert_eq!(
        project.call("files", json!({"glob": "*.rs", "path": "src/deep"})),
        "src/deep/lib.rs"
    );
    // Asking for an ignored folder by name is a choice.
    assert_eq!(
        project.call("files", json!({"path": "build"})),
        "build/out.js"
    );
    let short = project.call("files", json!({"limit": 1}));
    assert!(short.contains("1 of 4 files"), "{short}");
}

#[test]
fn read_shows_the_lines_asked_for() {
    let project = Project::new(&[("a.txt", "one\ntwo\nthree\n"), (".env", "KEY=hunter2\n")]);
    assert_eq!(
        project.call("read", json!({"path": "a.txt"})),
        "1\tone\n2\ttwo\n3\tthree\n"
    );
    assert_eq!(
        project.call("read", json!({"path": "a.txt", "start": 2, "lines": 1})),
        "2\ttwo\n\nLines 2 to 2 of 3."
    );
    assert_eq!(
        project.call("read", json!({"path": ".env"})),
        "1\tKEY=[removed]\n"
    );
    for wrong in [
        json!({"path": "a.txt", "start": 9}),
        json!({"path": "missing"}),
        json!({"path": "."}),
        json!({"path": "a.txt", "from": 1}),
        json!({}),
    ] {
        assert!(project.try_call("read", wrong.clone()).is_err(), "{wrong}");
    }
}

#[test]
fn nothing_outside_the_project_can_be_reached() {
    let project = Project::new(&[("a.txt", "")]);
    let outside = project.dir.path().join("private.txt");
    fs::write(&outside, "private").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, project.root().join("link")).unwrap();
    let mut paths = vec!["../private.txt", outside.to_str().unwrap()];
    if cfg!(unix) {
        paths.push("link");
    }
    for path in paths {
        let error = project.try_call("read", json!({"path": path})).unwrap_err();
        assert!(error.contains("outside the project"), "{error}");
    }
    assert_eq!(
        project.call("search", json!({"pattern": "private"})),
        "No matches."
    );
}

#[test]
fn search_groups_matches_by_file() {
    let project = Project::new(&[
        ("a.rs", "fn one() {\n    call();\n}\n"),
        ("b/c.rs", "// CALL\nother\n"),
        ("d.md", "call"),
    ]);
    assert_eq!(
        project.call("search", json!({"pattern": "call", "glob": "*.rs"})),
        "a.rs\n  2: call();\n\nb/c.rs\n  1: // CALL\n\n2 matching lines in 2 files."
    );
    assert_eq!(
        project.call(
            "search",
            json!({"pattern": "call()", "literal": true, "context": 1})
        ),
        "a.rs\n  1- fn one() {\n  2:     call();\n  3- }\n\n1 matching lines in 1 files."
    );
    let error = project.try_call("search", json!({"pattern": "call("}));
    assert!(error.unwrap_err().contains("literal"));
}

#[test]
fn search_stays_short_and_says_what_is_missing() {
    let many = "hit\n".repeat(30);
    let project = Project::new(&[("a", &many), ("b", &many), ("c", &many)]);
    let answer = project.call("search", json!({"pattern": "hit", "limit": 15}));
    assert!(answer.contains("a (10 of 30 matches)"), "{answer}");
    assert!(answer.contains("b (5 of 30 matches)"), "{answer}");
    assert!(answer.contains("Not shown:\n  c (30)"), "{answer}");
    assert!(
        answer.ends_with("90 matching lines in 3 files."),
        "{answer}"
    );
}

#[test]
fn search_shows_no_secrets() {
    let project = Project::new(&[
        (".env", "API=hunter2\n"),
        ("a.json", "{\"token\": \"hunter2\"}"),
    ]);
    let answer = project.call("search", json!({"pattern": "api|token"}));
    assert!(answer.contains("API=[removed]"), "{answer}");
    assert!(!answer.contains("hunter2"), "{answer}");
}

#[test]
fn knowledge_lists_reads_and_searches_notes() {
    let empty = Project::new(&[("a", "")]);
    assert_eq!(empty.call("knowledge", json!({})), "There are no notes.");

    let project = Project::new(&[
        (".gitignore", ".staffetta/"),
        (
            ".staffetta/knowledge/style.md",
            "# Code style\n\nUse tabs.\n",
        ),
        (".staffetta/knowledge/api/errors.md", "Error codes\n"),
        (".staffetta/staffetta.toml", ""),
    ]);
    assert_eq!(
        project.call("knowledge", json!({})),
        "api/errors.md: Error codes\nstyle.md: Code style"
    );
    let note = project.call("knowledge", json!({"note": "style.md"}));
    assert!(note.contains("Use tabs."));
    let found = project.call("knowledge", json!({"search": "tabs"}));
    assert!(found.contains("style.md\n"), "{found}");
    let outside = json!({"note": "../staffetta.toml"});
    assert!(project.try_call("knowledge", outside).is_err());
}

#[test]
fn a_missing_project_is_an_error() {
    assert!(Toolbox::new(Path::new("/no/such/folder"), &[], vec![]).is_err());
}

struct Echo;

impl Host for Echo {
    fn list(&self, _: Work) -> Vec<(String, String)> {
        vec![("explorer".to_owned(), "Finds files".to_owned())]
    }

    fn run(&self, work: Work, name: &str, request: &str) -> Result<String, String> {
        Ok(format!("{work:?} {name}: {request}"))
    }
}

#[test]
fn run_agent_names_the_agents_and_passes_the_request() {
    let dir = tempfile::tempdir().unwrap();
    let toolbox = Toolbox::new(dir.path(), &[], vec![Tool::RunAgent])
        .unwrap()
        .with_host(Echo);
    let call = |agent: &str| {
        json!({"id": 1, "method": "tools/call", "params": {"name": "run_agent",
            "arguments": {"agent": agent, "request": "look"}}})
    };
    let list = json!({"id": 1, "method": "tools/list"});
    let input = format!("{list}\n{}\n{}\n", call("explorer"), call("other"));
    let mut output = Vec::new();
    server::serve(&toolbox, input.as_bytes(), &mut output).unwrap();
    let output = String::from_utf8(output).unwrap();
    let lines: Vec<_> = output.lines().collect();
    assert!(lines[0].contains("- explorer: Finds files"), "{output}");
    assert!(lines[1].contains("Agent explorer: look"), "{output}");
    assert!(lines[2].contains("\"isError\":true"), "{output}");
}

#[test]
fn tools_of_the_user_are_offered_like_the_others() {
    let dir = tempfile::tempdir().unwrap();
    let toolbox = Toolbox::new(dir.path(), &[], vec![])
        .unwrap()
        .with_custom(vec![Custom {
            name: "issues".to_owned(),
            description: "Finds issues".to_owned(),
            schema: json!({"type": "object"}),
            read_only: true,
            run: Box::new(|arguments| Ok(format!("got {arguments}"))),
        }]);
    let list = json!({"id": 1, "method": "tools/list"});
    let call = json!({"id": 2, "method": "tools/call",
        "params": {"name": "issues", "arguments": {"a": 1}}});
    let mut output = Vec::new();
    server::serve(
        &toolbox,
        format!("{list}\n{call}\n").as_bytes(),
        &mut output,
    )
    .unwrap();
    let output = String::from_utf8(output).unwrap();
    assert!(output.contains("Finds issues"), "{output}");
    assert!(output.contains(r#"got {\"a\":1}"#), "{output}");
}

#[test]
fn a_note_of_the_project_hides_a_personal_one() {
    let project = Project::new(&[
        (".staffetta/knowledge/dates.md", "# Use UTC"),
        ("../mine/dates.md", "# Use local time"),
        ("../mine/style.md", "# Be brief about time"),
    ]);
    let list = project.try_call("knowledge", json!({})).unwrap();
    assert_eq!(list, "dates.md: Use UTC\nstyle.md: Be brief about time");
    let read = |note: &str| {
        project
            .try_call("knowledge", json!({ "note": note }))
            .unwrap()
    };
    assert!(read("dates.md").contains("UTC"));
    assert!(read("style.md").contains("brief"));
    let found = project
        .try_call("knowledge", json!({"search": "time"}))
        .unwrap();
    assert!(
        found.contains("brief") && !found.contains("local"),
        "{found}"
    );
}
