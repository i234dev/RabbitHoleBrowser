//! The native path operations record, number for number, what their first
//! implementation in script did (kept here as the reference).
use super::Path;
use rabbithole_js::{Realm, Value};

const REFERENCE: &str = r#"
(function (list, map) {
  const ops = [], fin = Number.isFinite, all = (...a) => a.every(fin), TAU = Math.PI * 2;
  let last = null, start = null;
  const put = (x, y) => ops.push(map[0] * x + map[2] * y + map[4], map[1] * x + map[3] * y + map[5]);
  const P = {
    moveTo(x, y) { if (!all(x, y)) return; ops.push(0); put(x, y); last = start = [x, y]; },
    lineTo(x, y) { if (!all(x, y)) return; if (!last) return P.moveTo(x, y); ops.push(1); put(x, y); last = [x, y]; },
    quadraticCurveTo(a, b, x, y) { if (!all(a, b, x, y)) return; if (!last) P.moveTo(a, b); ops.push(2); put(a, b); put(x, y); last = [x, y]; },
    bezierCurveTo(a, b, c, d, x, y) { if (!all(a, b, c, d, x, y)) return; if (!last) P.moveTo(a, b); ops.push(3); put(a, b); put(c, d); put(x, y); last = [x, y]; },
    closePath() { if (!last) return; ops.push(4); last = start; },
    rect(x, y, w, h) { if (!all(x, y, w, h)) return; P.moveTo(x, y); P.lineTo(x + w, y); P.lineTo(x + w, y + h); P.lineTo(x, y + h); P.closePath(); },
    ellipse(x, y, rx, ry, rot, a0, a1, ccw) {
      if (!all(x, y, rx, ry, rot, a0, a1)) return;
      let sweep = a1 - a0;
      if (!ccw && sweep >= TAU) sweep = TAU;
      else if (ccw && -sweep >= TAU) sweep = -TAU;
      else { if (!ccw && sweep < 0) sweep = (sweep % TAU) + TAU; if (ccw && sweep > 0) sweep = (sweep % TAU) - TAU; }
      const cr = Math.cos(rot), sr = Math.sin(rot);
      const pt = (a) => { const ex = rx * Math.cos(a), ey = ry * Math.sin(a); return [x + ex * cr - ey * sr, y + ex * sr + ey * cr]; };
      const d = (a) => { const ex = -rx * Math.sin(a), ey = ry * Math.cos(a); return [ex * cr - ey * sr, ex * sr + ey * cr]; };
      const p0 = pt(a0);
      if (last) P.lineTo(p0[0], p0[1]); else P.moveTo(p0[0], p0[1]);
      const n = Math.max(1, Math.ceil(Math.abs(sweep) / (Math.PI / 2)));
      const step = sweep / n, k = (4 / 3) * Math.tan(step / 4);
      for (let i = 0; i < n; i++) {
        const s = a0 + step * i, e = s + step;
        const ps = pt(s), pe = pt(e), ds = d(s), de = d(e);
        P.bezierCurveTo(ps[0] + k * ds[0], ps[1] + k * ds[1], pe[0] - k * de[0], pe[1] - k * de[1], pe[0], pe[1]);
      }
    },
    arcTo(x1, y1, x2, y2, r) {
      if (!all(x1, y1, x2, y2, r)) return;
      if (!last) P.moveTo(x1, y1);
      const [x0, y0] = last;
      const v1 = [x0 - x1, y0 - y1], v2 = [x2 - x1, y2 - y1];
      const l1 = Math.hypot(...v1), l2 = Math.hypot(...v2);
      const cross = v1[0] * v2[1] - v1[1] * v2[0];
      if (!l1 || !l2 || !r || Math.abs(cross) < 1e-9) { P.lineTo(x1, y1); return; }
      const ang = Math.acos(Math.max(-1, Math.min(1, (v1[0] * v2[0] + v1[1] * v2[1]) / (l1 * l2))));
      const dd = r / Math.tan(ang / 2);
      const t1 = [x1 + (v1[0] / l1) * dd, y1 + (v1[1] / l1) * dd], t2 = [x1 + (v2[0] / l2) * dd, y1 + (v2[1] / l2) * dd];
      const bis = [v1[0] / l1 + v2[0] / l2, v1[1] / l1 + v2[1] / l2], bl = Math.hypot(...bis);
      const dc = r / Math.sin(ang / 2);
      const c = [x1 + (bis[0] / bl) * dc, y1 + (bis[1] / bl) * dc];
      P.lineTo(t1[0], t1[1]);
      P.ellipse(c[0], c[1], r, r, 0, Math.atan2(t1[1] - c[1], t1[0] - c[0]), Math.atan2(t2[1] - c[1], t2[0] - c[0]), cross > 0);
    },
  };
  for (const [name, ...a] of list) P[name](...a);
  return ops;
})
"#;

/// xorshift64*: the same sequence in every run.
struct Random(u64);
impl Random {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545F4914F6CDD1D) >> 11) as f64 / (1u64 << 53) as f64
    }
    /// A coordinate, now and then one that is awkward.
    fn at(&mut self) -> f64 {
        match (self.next() * 40.0) as u32 {
            0 => 0.0,
            1 => f64::NAN,
            2 => f64::INFINITY,
            3 => 1e300,
            4..=12 => (self.next() * 40.0).floor() - 20.0,
            _ => self.next() * 800.0 - 200.0,
        }
    }
    fn angle(&mut self) -> f64 {
        use std::f64::consts::PI;
        match (self.next() * 12.0) as u32 {
            0 => 0.0,
            1 => PI * 2.0,
            2 => 6.283,
            3 => PI / 2.0,
            4 => -PI,
            5 => self.at(),
            _ => self.next() * 20.0 - 10.0,
        }
    }
}

#[test]
fn native_paths_record_what_the_script_did() {
    let mut realm = Realm::new();
    // (The values are held by this function alone.)
    realm.gc_enabled = false;
    let reference = realm.eval(REFERENCE, "reference.js").unwrap();
    let mut rnd = Random(0x9E37_79B9_7F4A_7C15);
    let array = |realm: &mut Realm, v: Vec<f64>| realm.new_array_value(v.into_iter().map(Value::Number).collect());
    let mut numbers = 0;
    for round in 0..1500 {
        let m = if round % 3 == 0 { super::IDENTITY } else { std::array::from_fn(|i| if i < 4 { rnd.next() * 4.0 - 2.0 } else { rnd.next() * 300.0 }) };
        let mut path = Path::default();
        let mut list = Vec::new();
        for _ in 0..1 + (rnd.next() * 6.0) as usize {
            let kind = (rnd.next() * 10.0) as u32;
            let ccw = rnd.next() < 0.5;
            let (name, v): (&str, Vec<f64>) = match kind {
                0 => ("moveTo", vec![rnd.at(), rnd.at()]),
                1 => ("lineTo", vec![rnd.at(), rnd.at()]),
                2 => ("quadraticCurveTo", (0..4).map(|_| rnd.at()).collect()),
                3 => ("bezierCurveTo", (0..6).map(|_| rnd.at()).collect()),
                4 => ("closePath", vec![]),
                5 => ("rect", (0..4).map(|_| rnd.at()).collect()),
                6 => ("arcTo", vec![rnd.at(), rnd.at(), rnd.at(), rnd.at(), rnd.at().abs()]),
                _ => {
                    let (rx, turn) = (rnd.at().abs(), kind == 9);
                    ("ellipse", vec![rnd.at(), rnd.at(), rx, if turn { rnd.at().abs() } else { rx }, if turn { rnd.angle() } else { 0.0 }, rnd.angle(), rnd.angle()])
                }
            };
            match kind {
                0 => path.move_to(&m, v[0], v[1]),
                1 => path.line_to(&m, v[0], v[1]),
                2 => path.quad_to(&m, v[..].try_into().unwrap()),
                3 => path.cubic_to(&m, v[..].try_into().unwrap()),
                4 => path.close(),
                5 => path.rect(&m, v[..].try_into().unwrap()),
                // (The native itself drops what is not finite here.)
                6 if super::finite(&v) => path.arc_to(&m, v[..].try_into().unwrap()),
                6 => {}
                _ => path.ellipse(&m, v[..].try_into().unwrap(), ccw),
            }
            let mut call = vec![Value::str(name)];
            call.extend(v.into_iter().map(Value::Number));
            if kind > 6 {
                call.push(Value::Bool(ccw));
            }
            list.push(realm.new_array_value(call));
        }
        let list = realm.new_array_value(list);
        let map = array(&mut realm, m.to_vec());
        let ops = realm.call(reference.clone(), Value::Undefined, &[list, map]).unwrap();
        let ops: Vec<f64> = realm.obj(ops.as_object().unwrap()).array_elements().unwrap().iter().map(|v| v.as_number().unwrap()).collect();
        let bits = |v: &[f64]| v.iter().map(|n| if n.is_nan() { u64::MAX } else { n.to_bits() }).collect::<Vec<_>>();
        assert_eq!(bits(&path.ops), bits(&ops), "round {round}");
        numbers += ops.len();
    }
    assert!(numbers > 20_000, "{numbers} numbers");
}
