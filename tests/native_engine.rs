// Run on native hosts with a private control directory and no active strips.
// This exercises IPC, background startup and shutdown without opening a mic.
#![cfg(any(windows, target_os = "macos"))]

use std::{
    fs,
    process::{Child, Command},
    thread,
    time::{Duration, Instant},
};

struct Engine(Child);
impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn native_service_round_trip() {
    let root = std::env::temp_dir().join(format!("mw-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let config = root.join("test.toml");
    fs::write(&config, "").unwrap();
    fs::write(
        config.with_extension("session.json"),
        r#"{"layout":{"ports":[],"sends":[]}}"#,
    )
    .unwrap();
    let command = || {
        let mut c = Command::new(env!("CARGO_BIN_EXE_mixwire"));
        c.env("LOCALAPPDATA", &root).env("TMPDIR", &root);
        c
    };
    let mut engine = Engine(
        command()
            .args(["--engine", "--config"])
            .arg(config)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        assert!(
            engine.0.try_wait().unwrap().is_none(),
            "engine exited during startup"
        );
        let result = command().args(["--control", "status"]).output().unwrap();
        if result.status.success() {
            assert!(String::from_utf8_lossy(&result.stdout).contains("0 channels"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        thread::sleep(Duration::from_millis(100));
    }
    assert!(command()
        .args(["--control", "stop"])
        .status()
        .unwrap()
        .success());
    loop {
        if let Some(status) = engine.0.try_wait().unwrap() {
            assert!(status.success());
            break;
        }
        assert!(Instant::now() < deadline, "engine hung on shutdown");
        thread::sleep(Duration::from_millis(100));
    }
    drop(engine);
    fs::remove_dir_all(root).unwrap();
}
