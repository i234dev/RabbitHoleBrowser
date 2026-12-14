//! Font memory probe: shapes mixed-script text, symbols and emoji with the
//! system fonts and prints the font context's memory report and the RSS:
//! `cargo run --release -p rabbithole-gfx --example font_mem`
use rabbithole_gfx::{Family, FontContext};

fn rss_kb() -> usize {
    if let Ok(s) = std::fs::read_to_string("/proc/self/status") {
        for l in s.lines() {
            if let Some(v) = l.strip_prefix("VmRSS:") {
                return v.trim().trim_end_matches("kB").trim().parse().unwrap_or(0);
            }
        }
    }
    std::process::Command::new("ps").args(["-o", "rss=", "-p", &std::process::id().to_string()]).output().ok().and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse().ok()).unwrap_or(0)
}

fn main() {
    let ctx = FontContext::with_system_fonts();
    println!("faces registered={} rss={:.1} MB", ctx.face_count(), rss_kb() as f64 / 1024.0);
    let lines = [
        "Breaking news: the quick brown fox jumps over the lazy dog 0123456789",
        "Это заголовок новостей на русском языке и греческий: Ελληνικά κείμενο",
        "العربية: هذا نص تجريبي    עברית: זהו טקסט לדוגמה",
        "日本語のニュース見出し 中文新闻标题 한국어 뉴스 제목",
        "हिन्दी समाचार    ไทย ข่าว    বাংলা খবর    தமிழ் செய்தி",
        "Symbols: \u{2605} \u{2606} \u{2713} \u{2717} \u{27A4} \u{25B6} \u{2699} \u{2709} \u{260E} \u{2764} \u{2B50} \u{21AA} \u{29C9} \u{1F5E8}",
        "Emoji: \u{1F600} \u{1F525} \u{1F44D} \u{1F4F0} \u{1F30D} \u{1F680} \u{1F1EA}\u{1F1F8} \u{2705} \u{274C}",
        "Math: \u{2211} \u{222B} \u{221A} \u{221E} \u{2248} \u{2260} \u{1D400} \u{1D538} \u{2200} \u{2203} \u{27E8}\u{27E9}",
        "Rare: \u{A7FF} \u{1F8B0} \u{10330} \u{13000} \u{1D300} \u{E000} \u{FFFD} \u{2FF0} \u{1F0A1} \u{1F000}",
    ];
    let font = ctx.select(Family::Sans, 400, false);
    for l in lines {
        let g = ctx.shape(font, 16.0, l, 0.0);
        for gl in &g {
            let _ = ctx.rasterize(gl.font, gl.glyph, 16.0);
        }
    }
    let (faces, bytes, glyphs, gbytes) = ctx.memory_report();
    let (mf, mb) = ctx.mapped_font_report();
    println!("mapped={}/{:.1}MB", mf, mb as f64 / 1048576.0);
    println!("fonts={}/{:.1}MB glyphs={}/{:.2}MB rss={:.1} MB", faces, bytes as f64 / 1048576.0, glyphs, gbytes as f64 / 1048576.0, rss_kb() as f64 / 1024.0);
}
