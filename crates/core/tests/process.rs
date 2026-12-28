use std::path::Path;
use std::time::Duration;

use staffetta_core::process::{EnvRules, ProcessError, ProcessSpec};

fn child(mode: &str) -> ProcessSpec {
    ProcessSpec::new(env!("CARGO_BIN_EXE_staffetta-test-child"), ".").arg(mode)
}

fn size(path: &Path) -> u64 {
    path.metadata().map(|m| m.len()).unwrap_or(0)
}

/// Waits for the grandchild to write, so stopping it means something.
async fn wait_for_beats(path: &Path) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while size(path) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the grandchild never started");
}

async fn assert_silent(path: &Path) {
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = size(path);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(size(path), before, "the grandchild is still running");
}

#[tokio::test]
async fn talks_both_ways() {
    let mut process = child("echo").start().unwrap();
    for text in ["first", "perché ✓"] {
        process.write_line(text).await.unwrap();
        assert_eq!(process.next_line().await.unwrap().as_deref(), Some(text));
    }
    process.close_stdin();
    assert_eq!(process.next_line().await.unwrap(), None);
    assert!(process.wait().await.unwrap().success());
}

#[tokio::test]
async fn arguments_arrive_untouched() {
    let tricky = ["two words", "$HOME", "a\"b", "%PATH%", "", "; rm x"];
    let mut process = child("args").args(tricky).start().unwrap();
    for expected in tricky {
        assert_eq!(
            process.next_line().await.unwrap().as_deref(),
            Some(expected)
        );
    }
}

#[tokio::test]
async fn cleans_the_environment_but_keeps_what_it_is_given() {
    // Cargo always sets this one for tests.
    const RULES: EnvRules = EnvRules {
        strip_prefixes: &[],
        strip: &["CARGO_PKG_NAME"],
        allow: &[],
    };
    let read = async |spec: ProcessSpec| spec.start().unwrap().next_line().await.unwrap().unwrap();
    let spec = child("env").arg("CARGO_PKG_NAME");
    assert_eq!(read(spec.clone()).await, "staffetta-core");
    assert_eq!(read(spec.clone().clean_env(RULES, &[])).await, "<unset>");
    let keep = ["CARGO_PKG_NAME".to_owned()];
    assert_eq!(
        read(spec.clone().clean_env(RULES, &keep)).await,
        "staffetta-core"
    );
    let given = spec.clean_env(RULES, &[]).env("CARGO_PKG_NAME", "given");
    assert_eq!(read(given).await, "given");
}

#[tokio::test]
async fn keeps_the_end_of_stderr() {
    let mut process = child("fail").start().unwrap();
    assert_eq!(process.wait().await.unwrap().code(), Some(3));
    assert!(process.stderr_tail().await.ends_with("the real reason"));
}

#[tokio::test]
async fn a_missing_program_is_explained() {
    let result = ProcessSpec::new("staffetta-no-such-program", ".").start();
    assert!(matches!(result, Err(ProcessError::NotFound { .. })));
}

#[tokio::test]
async fn stopping_stops_the_whole_tree() {
    for kind in ["same-group", "own-group"] {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("beats");
        let mut process = child("tree").arg(&file).arg(kind).start().unwrap();
        wait_for_beats(&file).await;
        process.stop().await.unwrap();
        assert_silent(&file).await;
    }
}

#[tokio::test]
async fn dropping_stops_the_whole_tree() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("beats");
    let process = child("tree").arg(&file).start().unwrap();
    wait_for_beats(&file).await;
    drop(process);
    assert_silent(&file).await;
}

#[tokio::test]
async fn nothing_is_left_behind_when_a_program_ends_by_itself() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("beats");
    let mut process = child("tree").arg(&file).arg("leave").start().unwrap();
    assert!(process.wait().await.unwrap().success());
    assert_silent(&file).await;
}
