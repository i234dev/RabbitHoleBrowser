//! Keep the built-in status page synchronized with committed measurements.
//! Only the small rendered table is embedded in the browser, not the baselines.
use std::{env, fmt::Write, fs, path::Path};

#[derive(Clone, Copy)]
struct Counts {
    passed: u64,
    total: u64,
    pages: u64,
}

fn number(value: &str) -> u64 {
    value
        .parse()
        .expect("invalid count in home-page measurement source")
}

fn read(root: &Path, relative: &str) -> String {
    let path = root.join(relative);
    println!("cargo:rerun-if-changed={}", path.display());
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {relative}: {e}"))
}

fn escaped(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn grouped(value: u64) -> String {
    let digits = value.to_string();
    let mut result = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            result.push(',');
        }
        result.push(ch);
    }
    result
}

/// The data lines of a tab-separated record file, each with `columns` fields.
fn records(text: &str, columns: usize) -> Vec<Vec<&str>> {
    text.lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .map(|line| {
            let fields: Vec<_> = line.split('\t').collect();
            assert_eq!(
                fields.len(),
                columns,
                "measurement records need {columns} tab-separated fields: {line}"
            );
            assert!(fields.iter().all(|f| !f.is_empty()), "empty field in measurement record: {line}");
            fields
        })
        .collect()
}

/// The record's source document, linked to its copy in the repository.
fn source_link(source: &str) -> String {
    assert!(
        source.starts_with("docs/") && !source.contains(['"', '<', '>', ' ']),
        "measurement source must be a repository document: {source}"
    );
    format!(
        "<span class=\"source\">Source: <a href=\"https://github.com/i234dev/RabbitHoleBrowser/blob/main/{source}\">{source}</a></span>"
    )
}

fn main() {
    // Explicit rerun-if lines below replace the default "any file changed"
    // rule, so the script must name itself.
    println!("cargo:rerun-if-changed=build.rs");
    let manifest = env::var_os("CARGO_MANIFEST_DIR").unwrap();
    let root = Path::new(&manifest).join("../..");
    let js = read(&root, "crates/js/tests/test262_baseline.txt");
    let fields: Vec<_> = js
        .lines()
        .find(|line| line.starts_with("total "))
        .expect("test262 baseline has no total")
        .split_whitespace()
        .collect();
    let test262 = Counts {
        passed: number(fields[1]),
        total: number(fields[1]) + number(fields[2]),
        pages: 0,
    };
    let test262_skipped = number(fields[3]);
    let css = read(&root, "crates/engine/tests/wpt-css-baseline.txt");
    let mut reftests = Counts {
        passed: 0,
        total: 0,
        pages: 0,
    };
    for line in css.lines().filter(|line| line.starts_with("dir ")) {
        let fields: Vec<_> = line.split_whitespace().collect();
        reftests.passed += number(fields[2]);
        reftests.total += number(fields[3]);
    }
    let summary = read(&root, "tools/wpt/summary.txt");
    let mut wpt = None;
    let mut dom = Counts {
        passed: 0,
        total: 0,
        pages: 0,
    };
    for line in summary.lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        let Some(&name) = fields.first() else {
            continue;
        };
        if name == "TOTAL" || name == "dom" || name.starts_with("dom/") {
            let counts = Counts {
                pages: number(fields[1]),
                passed: number(fields[2]),
                total: number(fields[3]),
            };
            if name == "TOTAL" {
                wpt = Some(counts);
            } else {
                dom.pages += counts.pages;
                dom.passed += counts.passed;
                dom.total += counts.total;
            }
        }
    }
    let wpt = wpt.expect("WPT summary has no TOTAL");
    let measurements = read(&root, "tools/metrics/measurements.tsv");
    let mut html = String::from("<table class=\"measurements\"><thead><tr><th>Suite</th><th>Latest result</th><th>Measured</th><th>Scope</th></tr></thead><tbody>\n");
    for fields in records(&measurements, 7) {
        let (id, label, recorded, date, scope, source, precision) = (
            fields[0], fields[1], fields[2], fields[3], fields[4], fields[5], fields[6],
        );
        let computed = match id {
            "test262" => Some(test262),
            "css" => Some(reftests),
            "wpt" => Some(wpt),
            "dom" => Some(dom),
            _ => None,
        };
        let (result, measured, scope) = if let Some(counts) = computed {
            assert_eq!(precision, "computed", "metric {id} comes from a baseline file");
            assert!(
                counts.total > 0 && counts.passed <= counts.total,
                "invalid counts for {id}"
            );
            let percent = counts.passed as f64 * 100. / counts.total as f64;
            let decimal_places = if id == "test262" { 2 } else { 1 };
            let result = format!(
                "{} / {} ({percent:.decimal_places$}%)",
                grouped(counts.passed),
                grouped(counts.total)
            );
            // A new baseline updates the result automatically. Until its date
            // is recorded, do not assign the old run's date to the new counts.
            let stamp = format!("{}/{}", counts.passed, counts.total);
            let measured = if stamp == recorded {
                date
            } else {
                "Date not recorded"
            };
            let scope = if id == "test262" {
                format!("{scope}; {} skipped", grouped(test262_skipped))
            } else if counts.pages > 0 {
                format!("{scope}; {} pages", grouped(counts.pages))
            } else {
                scope.into()
            };
            (result, measured, scope)
        } else {
            assert_eq!(precision, "recorded", "unknown metric source {id}");
            (recorded.to_string(), date, scope.to_string())
        };
        writeln!(html, "<tr id=\"metric-{}\"><th scope=\"row\">{}</th><td class=\"result\">{}</td><td class=\"measured\">{}</td><td class=\"scope\">{}{}</td></tr>", escaped(id), escaped(label), escaped(&result), escaped(measured), escaped(&scope), source_link(source)).unwrap();
    }
    html.push_str("</tbody></table>\n");
    let output = env::var_os("OUT_DIR").unwrap();
    fs::write(Path::new(&output).join("home-metrics.html"), html)
        .expect("cannot write home metrics");

    // Speedometer: one paired comparison with the previous release per
    // desktop platform, each measured on one machine.
    let speedometer = read(&root, "tools/metrics/speedometer.tsv");
    let mut html = String::from("<table class=\"measurements speedometer\"><thead><tr><th>Platform</th><th>Median ratio</th><th>Pairs</th><th>Measured</th><th>Machine and conditions</th></tr></thead><tbody>\n");
    for fields in records(&speedometer, 8) {
        let (id, platform, versions, ratio, pairs, date, scope, source) = (
            fields[0], fields[1], fields[2], fields[3], fields[4], fields[5], fields[6], fields[7],
        );
        assert!(number(pairs) > 0, "Speedometer record {id} needs a pair count");
        writeln!(html, "<tr id=\"speedometer-{}\"><th scope=\"row\">{}</th><td class=\"result\">{}<span class=\"versions\">{}</span></td><td class=\"pairs\">{}</td><td class=\"measured\">{}</td><td class=\"scope\">{}{}</td></tr>", escaped(id), escaped(platform), escaped(ratio), escaped(versions), escaped(pairs), escaped(date), escaped(scope), source_link(source)).unwrap();
    }
    html.push_str("</tbody></table>\n");
    fs::write(Path::new(&output).join("home-speedometer.html"), html)
        .expect("cannot write home Speedometer table");
    // The badge: the Cargo version, and the git revision when the build
    // names one (`RABBITHOLE_GIT_REV`), e.g. "0.2.65 (4635a20d)".
    println!("cargo:rerun-if-env-changed=RABBITHOLE_GIT_REV");
    let version = env::var("CARGO_PKG_VERSION").unwrap();
    let rev: String = env::var("RABBITHOLE_GIT_REV").unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_')).collect();
    let label = if rev.is_empty() { version } else { format!("{version} ({rev})") };
    fs::write(Path::new(&output).join("home-version.txt"), label).expect("cannot write home version");
}
