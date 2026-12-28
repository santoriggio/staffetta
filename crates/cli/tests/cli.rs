use assert_cmd::Command;

fn staffetta(dir: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_staffetta"));
    command.current_dir(dir);
    // The user's own folder must not change the tests.
    command.env("STAFFETTA_HOME", dir.join("personal"));
    command
}

#[test]
fn init_then_check() {
    let dir = tempfile::tempdir().unwrap();
    staffetta(dir.path()).arg("check").assert().failure();
    staffetta(dir.path()).arg("init").assert().success();
    staffetta(dir.path()).arg("check").assert().success();
    staffetta(dir.path()).arg("init").assert().failure();
}

#[test]
fn a_run_that_cannot_start_is_still_logged() {
    let dir = tempfile::tempdir().unwrap();
    staffetta(dir.path()).arg("init").assert().success();
    let config = "[systems.gone]\ntype = \"claude-code\"\ncommand = \"staffetta-no-such-cli\"\n";
    std::fs::write(dir.path().join(".staffetta/staffetta.toml"), config).unwrap();
    staffetta(dir.path())
        .args(["run", "hello"])
        .assert()
        .failure();
    let output = staffetta(dir.path()).arg("log").assert().success();
    let output = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert!(output.contains("hello"), "{output}");
    assert!(output.contains("staffetta-no-such-cli"), "{output}");
    staffetta(dir.path())
        .args(["run", "-m", "other", "hello"])
        .assert()
        .failure();
}

#[test]
fn check_reports_the_problems_of_every_agent() {
    let dir = tempfile::tempdir().unwrap();
    staffetta(dir.path()).arg("init").assert().success();
    let agents = dir.path().join(".staffetta/agents");
    for (name, prompt) in [
        ("good", "Hello."),
        ("lost", "+++\nmodel = \"nowhere/x\"\n+++\nHello."),
    ] {
        std::fs::create_dir(agents.join(name)).unwrap();
        std::fs::write(agents.join(name).join("agent.toml"), "description = \"A\"").unwrap();
        std::fs::write(agents.join(name).join("1-a.md"), prompt).unwrap();
    }
    let output = staffetta(dir.path()).arg("check").assert().failure();
    let output = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    assert!(
        output.contains("agent good is valid (1 prompt)"),
        "{output}"
    );
    assert!(
        output.contains("1-a: no system is called \"nowhere\""),
        "{output}"
    );
    staffetta(dir.path())
        .args(["try", "missing", "hello"])
        .assert()
        .failure();
}

#[test]
fn personal_agents_are_there_in_every_project() {
    let dir = tempfile::tempdir().unwrap();
    let init = ["init", "--personal"];
    staffetta(dir.path()).args(init).assert().success();
    staffetta(dir.path()).arg("init").assert().success();
    for agents in ["personal/agents", ".staffetta/agents"] {
        let agents = dir.path().join(agents);
        for name in [
            "both",
            if agents.ends_with("personal/agents") {
                "mine"
            } else {
                "ours"
            },
        ] {
            std::fs::create_dir(agents.join(name)).unwrap();
            std::fs::write(agents.join(name).join("agent.toml"), "description = \"A\"").unwrap();
            std::fs::write(agents.join(name).join("1-a.md"), "Hello.").unwrap();
        }
    }
    let output = staffetta(dir.path()).arg("check").assert().success();
    let output = String::from_utf8(output.get_output().stdout.clone()).unwrap();
    for expected in [
        "agent both is valid (1 prompt), used instead of your personal one",
        "agent mine is valid (1 prompt), personal",
        "agent ours is valid (1 prompt)\n",
        "not evaluated",
    ] {
        assert!(output.contains(expected), "{expected} not in {output}");
    }
}
