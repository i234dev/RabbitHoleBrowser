//! `integrity` on the scripts of a page's markup, through the real UI and
//! renderer processes.
#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs::{self, File};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

#[path = "support/scratch.rs"]
mod scratch;
use scratch::scratch_dir;
#[path = "support/integrity_site.rs"]
mod integrity_site;

fn session(url: &str, expected: &str, multiprocess: &str) {
    let dir = scratch_dir("script-integrity");
    let (script, out, err) = (dir.0.join("script"), dir.0.join("stdout"), dir.0.join("stderr"));
    fs::write(&script, format!("open {url}\nwait-load 20\nwait-eval window.result {expected}\n")).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_rabbithole"))
        .arg("ui-session").arg(&script).arg("--shots").arg(&dir.0)
        .env("RH_MULTIPROCESS", multiprocess)
        .env("RH_PROCESS_MODEL", "site")
        .env("RH_DISK_CACHE", "0")
        .env_remove("RH_SANDBOX")
        .env_remove("RH_NO_CORS")
        .env("RABBITHOLE_PROFILE", dir.0.join("profile"))
        .env("TMPDIR", &dir.0).env("TEMP", &dir.0).env("TMP", &dir.0)
        .stdin(Stdio::null())
        .stdout(File::create(&out).unwrap())
        .stderr(File::create(&err).unwrap())
        .spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(120);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("session timeout\n{}\n{}", fs::read_to_string(&out).unwrap(), fs::read_to_string(&err).unwrap());
        }
        thread::sleep(Duration::from_millis(25));
    };
    let (report, errors) = (fs::read_to_string(&out).unwrap(), fs::read_to_string(&err).unwrap());
    assert!(status.success() && report.lines().any(|line| line == "crashes: 0"), "{status}\n{report}\n{errors}");
}

#[test]
fn markup_script_integrity_with_a_process_per_site() {
    session(&integrity_site::start(), integrity_site::EXPECTED, "1");
}

#[test]
fn markup_script_integrity_in_a_single_process() {
    session(&integrity_site::start(), integrity_site::EXPECTED, "0");
}

#[test]
fn policy_and_integrity_with_a_process_per_site() {
    session(&integrity_site::start_with_policy(), integrity_site::POLICY_EXPECTED, "1");
}

#[test]
fn policy_and_integrity_in_a_single_process() {
    session(&integrity_site::start_with_policy(), integrity_site::POLICY_EXPECTED, "0");
}
