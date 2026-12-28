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
