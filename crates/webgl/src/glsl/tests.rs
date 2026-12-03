use super::*;

fn run_frag(src: &str) -> [f32; 4] {
    let c = compile(src, false, 300, &Limits::default()).unwrap_or_else(|e| panic!("{e}\n{src}"));
    let mut mem = c.memory();
    assert_eq!(c.run(&mut mem, &exec::NoTextures), Outcome::Done);
    let out = c.interface.iter().find(|i| i.storage == ast::Storage::FragOut).map(|i| i.addr).or_else(|| c.builtin("gl_FragColor")).unwrap();
    let a = out as usize;
    [0, 1, 2, 3].map(|i| f32::from_bits(mem[a + i]))
}

fn es3(body: &str) -> String {
    format!("#version 300 es\nprecision highp float;\nprecision highp int;\nout vec4 o;\n{body}")
}

fn fails(src: &str, version: u32) {
    assert!(compile(src, false, version, &Limits::default()).is_err(), "should not compile:\n{src}");
}

#[test]
fn loops_ints_and_arrays() {
    let v = run_frag(&es3(
        "void main() { int s = 0; float a[4]; for (int i = 0; i < 4; ++i) { a[i] = float(i * i); s += i; }
         int j = 0; while (true) { if (j == 3) break; j++; }
         o = vec4(float(s), a[3], float(j), a[int(a[1])]); }",
    ));
    assert_eq!(v, [6.0, 9.0, 3.0, 1.0]);
}

#[test]
fn functions_structs_and_out_parameters() {
    let v = run_frag(&es3(
        "struct S { vec2 p; int n; };
         void split(in S s, out float x, inout float y) { x = s.p.x; y += s.p.y * float(s.n); }
         float twice(float v) { return v * 2.0; }
         void main() { S s = S(vec2(1.5, 2.0), 3); float x, y = 1.0; split(s, x, y); o = vec4(x, y, twice(x), s.p.y); }",
    ));
    assert_eq!(v, [1.5, 7.0, 3.0, 2.0]);
}

#[test]
fn matrices_and_swizzles() {
    let v = run_frag(&es3(
        "void main() { mat2 m = mat2(1.0, 2.0, 3.0, 4.0); vec2 r = m * vec2(1.0, 1.0); vec2 l = vec2(1.0, 1.0) * m;
         vec4 t = vec4(0.0); t.zx = r; t.yw = l.yx; mat3 big = mat3(m); o = t + vec4(0.0, big[2][2] - 1.0, 0.0, 0.0); }",
    ));
    assert_eq!(v, [6.0, 7.0, 4.0, 3.0]);
}

#[test]
fn switch_and_bit_operations() {
    let v = run_frag(&es3(
        "void main() { uint u = 0xF0u; int k = 2; float r = 0.0;
         switch (k) { case 1: r = 1.0; break; case 2: r = 2.0; case 3: r += 1.0; break; default: r = -1.0; }
         o = vec4(r, float(u >> 4u), float((5 & 3) | 8), float(~0)); }",
    ));
    assert_eq!(v, [3.0, 15.0, 9.0, -1.0]);
}

#[test]
fn essl1_programs_and_constants() {
    let src = "precision mediump float; const int N = 3; uniform float u;
        float f(float x) { return x + 1.0; }
        void main() { float s = 0.0; for (int i = 0; i < N; i++) { s += f(float(i)); } gl_FragColor = vec4(s, float(N), 0.0, 1.0); }";
    let c = compile(src, false, 100, &Limits::default()).unwrap();
    let mut mem = c.memory();
    c.run(&mut mem, &exec::NoTextures);
    let a = c.builtin("gl_FragColor").unwrap() as usize;
    assert_eq!(f32::from_bits(mem[a]), 6.0);
    assert_eq!(f32::from_bits(mem[a + 1]), 3.0);
}

#[test]
fn rejects_invalid_shaders() {
    fails("precision mediump float; void main() { int i = 1.0; }", 100);
    fails("precision mediump float; void main() { float a; a = 1; }", 100);
    fails("precision mediump float; void main() { for (int i = 0; i < 3; i++) { i = 2; } }", 100);
    fails("precision mediump float; void main() { int i = 0; while (i < 2) i++; }", 100);
    fails("precision mediump float; float f(float x) { return f(x); } void main() { f(1.0); }", 100);
    fails("void main() { float x = 1.0; }", 100); // fragment float has no default precision
    fails("precision mediump float; uniform float u; void main() { u = 1.0; }", 100);
    fails("precision mediump float; void main() { vec2 v; v.xx = vec2(1.0); }", 100);
    fails(&es3("void main() { int a[2]; a[2] = 1; o = vec4(0.0); }"), 300);
    fails(&es3("void main() { o = vec4(1.0, 2.0); }"), 300);
    fails("precision mediump float; void main() { gl_FragColor = vec4(1.0) % 2.0; }", 100);
}

#[test]
fn integer_literal_and_constant_folding() {
    let v = run_frag(&es3("const int A = 3 * 4; float arr[A / 2]; void main() { o = vec4(float(arr.length()), float(A), 0.0, 0.0); }"));
    assert_eq!(v, [6.0, 12.0, 0.0, 0.0]);
}

#[test]
fn literal_constructors_need_no_default_float_precision() {
    assert_eq!(run_frag("void main() { gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0); }"), [0.0, 1.0, 0.0, 1.0]);
}

#[test]
fn uniform_packing_fills_columns_and_rejects_overflow() {
    use crate::program::pack_uniforms_for_tests as pack;
    assert!(pack(vec![(1, 1); 16], 4));
    assert!(!pack(vec![(1, 1); 17], 4));
    assert!(pack(vec![(1, 4)], 4) && !pack(vec![(1, 5)], 4));
    assert!(pack(vec![(3, 1); 4], 4) && !pack(vec![(3, 1); 5], 4));
    assert!(pack(vec![(2, 1); 8], 4) && !pack(vec![(2, 1); 9], 4));
    assert!(pack(vec![(3, 4), (1, 4)], 4));
}
