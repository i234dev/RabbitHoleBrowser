//! What a removed frame held is freed while the tab stays on its page.

use super::*;

fn eval(h: &ContentHandle, rx: &Received, tab: u64, js: &str) -> String {
    h.send(ToContent::Eval(js.to_string()));
    match wait_for(rx, tab, Duration::from_secs(10), |m| matches!(m, FromContent::EvalResult(_))) {
        Some((_, FromContent::EvalResult(r))) => r,
        _ => panic!("no evaluation result"),
    }
}

#[test]
fn pages_of_removed_frames_are_freed_without_a_navigation() {
    let tab = unique_tab();
    super::super::worker::TEST_PARKED.lock().unwrap().push((tab, None));
    let (sink, rx) = sink();
    let h = spawn(tab, &sink);
    load(&h, "<!doctype html><body><p>page</p><script>var log='';\
        (function next(k){if(k==5){log='done';return}var f=document.createElement('iframe');\
        f.srcdoc='<p>frame</p><script>document.title=1<\\/script>';\
        f.onload=function(){setTimeout(function(){f.remove();setTimeout(next,20,k+1)},20)};\
        document.body.appendChild(f)})(0)</script></body>");
    wait_for(&rx, tab, Duration::from_secs(30), is_frame).expect("first frame");
    let parked = || super::super::worker::TEST_PARKED.lock().unwrap().iter().find(|e| e.0 == tab).unwrap().1;
    let start = Instant::now();
    while !eval(&h, &rx, tab, "log").contains("done") {
        assert!(start.elapsed() < Duration::from_secs(30), "the frames did not come and go");
        std::thread::sleep(Duration::from_millis(50));
    }
    // (The last sleep with the answers of the page still on their way may come before the slices.)
    let start = Instant::now();
    while parked() != Some(false) {
        assert!(start.elapsed() < Duration::from_secs(10), "asleep with pages parked: {:?}", parked());
        std::thread::sleep(Duration::from_millis(50));
    }
}
