//! Reporting API (W3C Reporting): the `Reporting-Endpoints` header and the
//! JSON of CSP violation reports.

use crate::csp::{json_string, Violation};
use crate::url::Url;

/// Whether `url` is a potentially trustworthy endpoint: https / wss, or a
/// loopback http / ws URL.
fn trustworthy(url: &Url) -> bool {
    match url.scheme.as_str() {
        "https" | "wss" => true,
        "http" | "ws" => {
            let host = url.host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
            host == "localhost" || host.ends_with(".localhost") || host == "::1" || host.starts_with("127.") && host.split('.').count() == 4
        }
        _ => false,
    }
}

/// Parse a `Reporting-Endpoints` header (a structured-field dictionary of
/// strings) into (name, URL) pairs: URLs are resolved against `base`, and
/// members that are not strings, or whose URL is not potentially
/// trustworthy, are ignored. A syntax error ends the list.
pub fn parse_reporting_endpoints(value: &str, base: &Url) -> Vec<(String, Url)> {
    let mut out: Vec<(String, Url)> = Vec::new();
    let b = value.as_bytes();
    let mut i = 0;
    let ows = |i: &mut usize| {
        while *i < b.len() && (b[*i] == b' ' || b[*i] == b'\t') {
            *i += 1;
        }
    };
    loop {
        ows(&mut i);
        if i >= b.len() {
            break;
        }
        // key
        let start = i;
        if !(b[i].is_ascii_lowercase() || b[i] == b'*') {
            break;
        }
        while i < b.len() && (b[i].is_ascii_lowercase() || b[i].is_ascii_digit() || matches!(b[i], b'_' | b'-' | b'.' | b'*')) {
            i += 1;
        }
        let name = value[start..i].to_string();
        // value (a key without one is boolean true: not a string)
        let mut text: Option<String> = None;
        if i < b.len() && b[i] == b'=' {
            i += 1;
            if i < b.len() && b[i] == b'"' {
                i += 1;
                let mut s = String::new();
                let mut closed = false;
                while i < b.len() {
                    match b[i] {
                        b'\\' if i + 1 < b.len() && matches!(b[i + 1], b'"' | b'\\') => {
                            s.push(b[i + 1] as char);
                            i += 2;
                        }
                        b'"' => {
                            i += 1;
                            closed = true;
                            break;
                        }
                        c if (0x20..0x7f).contains(&c) => {
                            s.push(c as char);
                            i += 1;
                        }
                        _ => return out,
                    }
                }
                if !closed {
                    return out;
                }
                text = Some(s);
            } else {
                // A token, number or other bare item.
                while i < b.len() && b[i] != b',' && b[i] != b';' && b[i] != b' ' && b[i] != b'\t' {
                    i += 1;
                }
            }
        }
        // parameters
        while i < b.len() && b[i] == b';' {
            i += 1;
            while i < b.len() && b[i] != b',' && b[i] != b';' && b[i] != b' ' && b[i] != b'\t' {
                i += 1;
            }
        }
        if let Some(url) = text.and_then(|t| base.join(&t)).filter(trustworthy) {
            out.retain(|(n, _)| *n != name);
            out.push((name, url));
        }
        ows(&mut i);
        if i >= b.len() {
            break;
        }
        if b[i] != b',' {
            break;
        }
        i += 1;
    }
    out
}

/// The `CSPViolationReportBody` of a violation as a JSON object (the
/// camelCase attribute names; unknown values are `null`).
pub fn csp_violation_body_json(violation: &Violation, document_url: &str, blocked_url: &str, sample: &str, status: u16) -> String {
    format!(
        "{{\"blockedURL\":{},\"columnNumber\":null,\"disposition\":{},\"documentURL\":{},\"effectiveDirective\":{},\"lineNumber\":null,\"originalPolicy\":{},\"referrer\":\"\",\"sample\":{},\"sourceFile\":null,\"statusCode\":{status}}}",
        json_string(blocked_url),
        json_string(if violation.report_only { "report" } else { "enforce" }),
        json_string(document_url),
        json_string(&violation.effective_directive),
        json_string(&violation.original_policy),
        json_string(sample),
    )
}

/// `{"type","url","body"}`: a report as the page's observers see it.
pub fn report_buffer_json(kind: &str, url: &str, body: &str) -> String {
    format!("{{\"type\":{},\"url\":{},\"body\":{body}}}", json_string(kind), json_string(url))
}

/// The `application/reports+json` payload delivering one report.
pub fn report_delivery_json(kind: &str, age_ms: u64, url: &str, user_agent: &str, body: &str) -> String {
    format!("[{{\"type\":{},\"age\":{age_ms},\"url\":{},\"user_agent\":{},\"body\":{body}}}]", json_string(kind), json_string(url), json_string(user_agent))
}

/// The delivery payload of a CSP violation report for the document at
/// `url` (`csp-violation`).
pub fn csp_violation_report_json(violation: &Violation, document_url: &str, blocked_url: &str, sample: &str, status: u16, user_agent: &str) -> String {
    report_delivery_json("csp-violation", 0, document_url, user_agent, &csp_violation_body_json(violation, document_url, blocked_url, sample, status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reporting_endpoints_header() {
        let base = Url::parse_absolute("https://example.test/dir/page").unwrap();
        let names = |v: &str| parse_reporting_endpoints(v, &base).into_iter().map(|(n, u)| format!("{n}={u}")).collect::<Vec<_>>();
        assert_eq!(names("a=\"https://r.test/x\", b=\"/rel\""), ["a=https://r.test/x", "b=https://example.test/rel"]);
        assert_eq!(names("a=\"http://r.test/x\", b=\"http://127.0.0.1:81/y\", c=\"http://localhost/z\""), ["b=http://127.0.0.1:81/y", "c=http://localhost/z"]);
        assert_eq!(names("a=\"https://r.test/a\";x=1, n=5, t=token, k, e=\"https://e.test/\""), ["a=https://r.test/a", "e=https://e.test/"]);
        assert_eq!(names("a=\"https://r.test/\",b=\"https://s.test/\""), ["a=https://r.test/", "b=https://s.test/"]);
        assert!(names("").is_empty() && names("=== junk").is_empty());
        assert_eq!(names("a=\"https://one.test/\", a=\"https://two.test/\""), ["a=https://two.test/"]);
    }

    #[test]
    fn violation_report_json() {
        let me = Url::parse_absolute("https://example.test/").unwrap();
        let p = crate::csp::parse_header("img-src 'none'; report-to g", &me, false);
        let v = crate::csp::check_url(&p, "img-src", &Url::parse_absolute("https://x.test/i.png").unwrap(), false).remove(0);
        let json = csp_violation_report_json(&v, "https://example.test/", "https://x.test/i.png", "", 200, "UA/1");
        assert_eq!(
            json,
            "[{\"type\":\"csp-violation\",\"age\":0,\"url\":\"https://example.test/\",\"user_agent\":\"UA/1\",\"body\":{\"blockedURL\":\"https://x.test/i.png\",\"columnNumber\":null,\"disposition\":\"enforce\",\"documentURL\":\"https://example.test/\",\"effectiveDirective\":\"img-src\",\"lineNumber\":null,\"originalPolicy\":\"img-src 'none'; report-to g\",\"referrer\":\"\",\"sample\":\"\",\"sourceFile\":null,\"statusCode\":200}}]"
        );
    }
}
