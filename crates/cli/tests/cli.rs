use assert_cmd::Command;

fn staffetta(dir: &std::path::Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_staffetta"));
    command.current_dir(dir);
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
