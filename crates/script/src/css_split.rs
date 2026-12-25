//! Splits style sheet text into top-level chunks for the CSSOM shim.

use rabbithole_js::{JsResult, JsStr, Realm, Value};

/// The chunks of a text: prelude and block (`None` for a statement ending
/// with `;`), and what follows the last rule without being one.
#[derive(Default)]
pub(crate) struct Chunks {
    pub chunks: Vec<(Vec<u16>, Option<Vec<u16>>)>,
    pub tail: Option<Vec<u16>>,
}

/// White space of `String.prototype.trim` and `\s`.
fn space(u: u16) -> bool {
    matches!(u, 9..=13 | 0x20 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff)
}

fn trimmed(v: &[u16]) -> &[u16] {
    let Some(a) = v.iter().position(|&u| !space(u)) else { return &[] };
    let b = v.iter().rposition(|&u| !space(u)).unwrap_or(a);
    &v[a..=b]
}

/// `/^\s*--[^\s:]+\s*:/`: the start of a custom property, whose value may be
/// a block.
fn custom_property(head: &[u16]) -> bool {
    let is = |i: usize, c: u8| head.get(i) == Some(&(c as u16));
    let skip = |mut i: usize, f: &dyn Fn(u16) -> bool| {
        while head.get(i).is_some_and(|&u| f(u)) {
            i += 1;
        }
        i
    };
    let start = skip(0, &space);
    if !is(start, b'-') || !is(start + 1, b'-') {
        return false;
    }
    let end = skip(start + 2, &|u| !space(u) && u != b':' as u16);
    end > start + 2 && is(skip(end, &space), b':')
}

/// Split `src`; with `declarations`, text that is no rule is kept as
/// statements and custom properties may hold blocks.
pub(crate) fn split_rules(src: &[u16], declarations: bool) -> Chunks {
    const fn c(b: u8) -> u16 {
        b as u16
    }
    const BACKSLASH: u16 = c(b'\\');
    const SLASH: u16 = c(b'/');
    const STAR: u16 = c(b'*');
    let n = src.len();
    let mut out = Chunks::default();
    // Comments before a block count as one space: (start, end) of those
    // since `start`.
    let mut comments: Vec<(usize, usize)> = Vec::new();
    let text = |start: usize, end: usize, comments: &[(usize, usize)]| {
        let mut v = Vec::new();
        let mut at = start.min(n);
        for &(a, b) in comments.iter().filter(|c| c.0 >= start) {
            v.extend_from_slice(&src[at..a]);
            v.push(c(b' '));
            at = b;
        }
        v.extend_from_slice(&src[at..end.clamp(at, n)]);
        v
    };
    let (mut i, mut start, mut depth) = (0usize, 0usize, 0i32);
    // The prelude of the block being read, and where the block starts.
    let mut open: Option<(Vec<u16>, usize)> = None;
    let mut closes: Vec<u16> = Vec::new();
    while i < n {
        let u = src[i];
        if u == BACKSLASH {
            i += 2;
            continue;
        }
        if u == SLASH && src.get(i + 1) == Some(&STAR) {
            let end = src[i + 2..].windows(2).position(|w| w == [STAR, SLASH]).map_or(n, |k| i + 2 + k + 2);
            if depth == 0 && open.is_none() {
                comments.push((i, end));
            }
            i = end;
            continue;
        }
        if u == c(b'"') || u == c(b'\'') {
            i += 1;
            while i < n && src[i] != u {
                if src[i] == BACKSLASH {
                    i += 1;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        if u == c(b'(') || u == c(b'[') {
            closes.push(if u == c(b'(') { c(b')') } else { c(b']') });
            i += 1;
            continue;
        }
        if let Some(&close) = closes.last() {
            if u == close {
                closes.pop();
            }
            i += 1;
            continue;
        }
        if u == c(b'{') {
            if depth == 0 {
                let head = text(start, i, &comments);
                if !declarations || !custom_property(&head) {
                    open = Some((head, i + 1));
                }
            }
            depth += 1;
        } else if u == c(b'}') {
            depth -= 1;
            if depth == 0 && open.is_some() {
                if let Some((prelude, from)) = open.take() {
                    out.chunks.push((trimmed(&prelude).to_vec(), Some(src[from..i].to_vec())));
                }
                start = i + 1;
                comments.clear();
            } else if depth < 0 {
                depth = 0;
                start = i + 1;
                comments.clear();
            }
        } else if u == c(b';') && depth == 0 {
            let statement = text(start, i, &comments);
            let statement = trimmed(&statement);
            if !statement.is_empty() {
                out.chunks.push((statement.to_vec(), None));
            }
            start = i + 1;
            comments.clear();
        }
        i += 1;
    }
    if let Some((prelude, from)) = open.filter(|_| depth > 0) {
        out.chunks.push((trimmed(&prelude).to_vec(), Some(src[from.min(n)..].to_vec())));
        return out;
    }
    let tail = text(start, n, &comments);
    let tail = trimmed(&tail);
    if !tail.is_empty() {
        if declarations {
            out.chunks.push((tail.to_vec(), None));
        } else {
            out.tail = Some(tail.to_vec());
        }
    }
    out
}

/// `splitRules(text, declarations)`: `[prelude, block | null, ..., tail?]`.
pub(crate) fn native(realm: &mut Realm, _: Value, args: &[Value]) -> JsResult<Value> {
    let text = realm.to_string(args.first().cloned().unwrap_or(Value::Undefined))?;
    let declarations = args.get(1).is_some_and(|v| v.truthy());
    let out = split_rules(text.as_units(), declarations);
    let string = |v: &[u16]| Value::String(JsStr::from_slice(v));
    let mut flat = Vec::with_capacity(out.chunks.len() * 2 + 1);
    for (prelude, block) in &out.chunks {
        flat.push(string(prelude));
        flat.push(block.as_ref().map_or(Value::Null, |b| string(b)));
    }
    flat.extend(out.tail.as_ref().map(|t| string(t)));
    Ok(realm.new_array_value(flat))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the splitter was in script, as the reference.
    const REFERENCE: &str = r#"
  function splitRulesRaw(src, declarations) {
    const out = [];
    let i = 0, n = src.length, start = 0;
    let depth = 0, prelude = null, blockStart = 0;
    const closes = [];
    while (i < n) {
      const c = src[i];
      if (c === '\\') { i += 2; continue; }
      if (c === '/' && src[i + 1] === '*') {
        const e = src.indexOf('*/', i + 2);
        if (depth === 0 && prelude === null) {
          // Drop comments from preludes.
          src = src.slice(0, i) + ' ' + src.slice(e < 0 ? n : e + 2);
          n = src.length;
          continue;
        }
        i = e < 0 ? n : e + 2;
        continue;
      }
      if (c === '"' || c === "'") {
        i++;
        while (i < n && src[i] !== c) { if (src[i] === '\\') i++; i++; }
        i++;
        continue;
      }
      if (c === '(' || c === '[') {
        closes.push(c === '(' ? ')' : ']');
        i++;
        continue;
      }
      if (closes.length) {
        if (c === closes[closes.length - 1]) closes.pop();
        i++;
        continue;
      }
      if (c === '{') {
        if (depth === 0) {
          const head = src.slice(start, i);
          if (!declarations || !/^\s*--[^\s:]+\s*:/.test(head)) {
            prelude = head;
            blockStart = i + 1;
          }
        }
        depth++;
      } else if (c === '}') {
        depth--;
        if (depth === 0 && prelude !== null) {
          out.push({ prelude: prelude.trim(), block: src.slice(blockStart, i) });
          prelude = null;
          start = i + 1;
        } else if (depth < 0) { depth = 0; start = i + 1; }
      } else if (c === ';' && depth === 0) {
        const p = src.slice(start, i).trim();
        if (p) out.push({ prelude: p, block: null });
        start = i + 1;
      }
      i++;
    }
    if (depth > 0 && prelude !== null) out.push({ prelude: prelude.trim(), block: src.slice(blockStart) });
    else if (!declarations) {
      // Text after the last rule that is no rule (insertRule rejects it).
      const tail = src.slice(start).trim();
      if (tail) out.tail = tail;
    } else if (declarations) {
      const tail = src.slice(start).trim();
      if (tail) out.push({ prelude: tail, block: null });
    }
    return out;
  }
"#;

    fn hex(v: &[u16]) -> String {
        v.iter().map(|u| format!("{u:04x}")).collect()
    }

    #[test]
    fn splits_as_the_script_did() {
        const PIECES: [&str; 40] = [
            "a", "b:c", " ", "\n", "{", "}", "{", "}", ";", ";", "(", ")", "[", "]", "'", "\"", "\\", "/*", "*/", "/* x */", "/", "*", "@media x", "--v", "--v:", ":", ".k",
            "\u{a0}", "\u{feff}", "\u{1f600}", "/*;*/", "/*{*/", "/*}*/", "'}'", "url(a;b)", "\\{", "\\", "<!--", "-->", "--",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        let texts: Vec<Vec<u16>> = (0..6000).map(|_| (0..next(24)).map(|_| PIECES[next(PIECES.len())]).collect::<String>().encode_utf16().collect()).collect();
        let list = texts.iter().map(|t| format!("'{}'", hex(t))).collect::<Vec<_>>().join(",");
        let script = format!(
            "{REFERENCE}
            const hex = (s) => s === null ? 'null' : s.split('').map((c) => c.charCodeAt(0).toString(16).padStart(4, '0')).join('');
            for (const t of [{list}]) for (const d of [false, true]) {{
                const s = (t.match(/..../g) || []).map((h) => String.fromCharCode(parseInt(h, 16))).join('');
                const out = splitRulesRaw(s, d);
                console.log(out.map((c) => hex(c.prelude) + '|' + hex(c.block)).join(',') + (out.tail ? '+' + hex(out.tail) : ''));
            }}"
        );
        let (mut env, mut host) = crate::tests::setup("<body></body>");
        let want = crate::tests::run(&mut env, &mut host, &script);
        assert!(env.errors().is_empty(), "{:?}", env.errors());
        assert_eq!(want.len(), texts.len() * 2);
        for (k, want) in want.iter().enumerate() {
            let out = split_rules(&texts[k / 2], k % 2 == 1);
            let got = out.chunks.iter().map(|(p, b)| format!("{}|{}", hex(p), b.as_ref().map_or("null".into(), |b| hex(b)))).collect::<Vec<_>>().join(",")
                + &out.tail.as_ref().map_or(String::new(), |t| format!("+{}", hex(t)));
            assert_eq!(&got, want, "declarations {}: {:?}", k % 2 == 1, String::from_utf16_lossy(&texts[k / 2]));
        }
    }
}
