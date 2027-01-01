//! Files saved for a tool carry the system's mark of a downloaded file.
#![cfg(any(windows, target_os = "macos"))]

mod support;

use rabbithole_net::{Fetcher, Request};

fn mark(path: &std::path::Path) -> Option<String> {
    #[cfg(windows)]
    return std::fs::read_to_string(format!("{}:Zone.Identifier", path.display())).ok();
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("/usr/bin/xattr").args(["-p", "com.apple.quarantine"]).arg(path).output().unwrap();
        out.status.success().then(|| String::from_utf8(out.stdout).unwrap())
    }
}

#[test]
fn a_file_saved_from_a_server_is_marked_as_downloaded() {
    support::isolate_cache();
    let server = support::serve(|_| support::ok("contents"));
    let dest = std::env::temp_dir().join(format!("rabbithole-origin-mark-{}", std::process::id()));
    Fetcher::isolated().download(&Request::get(server.url("/file?token=secret")), &dest, |_, _| true).unwrap();
    let (contents, mark) = (std::fs::read(&dest).unwrap(), mark(&dest));
    std::fs::remove_file(&dest).unwrap();
    assert_eq!(contents, b"contents");
    let mark = mark.expect("a mark");
    assert!(!mark.contains("secret") && !mark.contains("127.0.0.1"), "{mark}");
    assert!(mark.contains(if cfg!(windows) { "ZoneId=3" } else { ";RabbitHole;" }), "{mark}");
}
