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
fn storage_limits_apply_before_lowering_on_both_paths() {
    for for_translation in [false, true] {
        let limits = Limits { for_translation, ..Limits::default() };
        let build = |body: &str| compile(&es3(body), false, 300, &limits);
        let c = build("void main(){ mat4 a[1024]; o = a[0][0]; }").unwrap();
        assert!(c.program.init.len() <= front::stage_cells(&limits));
        for body in [
            "void main(){ mat4 a[1025]; }",
            "struct A { float a[8192]; }; struct B { A b[2]; float c; }; void main(){}",
            "uniform U { vec4 x[1024]; } u[5]; void main(){}",
            "void f(vec4 a[4097]); void main(){}",
            "float[16385] f(); void main(){}",
            "struct A { float f[8193]; }; void main(){ A x; A a[] = A[](x,x); }",
        ] {
            let error = build(body).unwrap_err();
            assert!(error.contains("cell limit"), "{body} -> {error}");
        }
        // The whole stage: what a driver gets has the lower limit.
        let arrays = |n: usize| format!("void main(){{ {} }}", (0..n).map(|i| format!("float a{i}[16384];")).collect::<String>());
        // The declarations fit, but the array-valued temporaries do not.
        let temporaries = |n: usize| format!("void main(){{ float a[16384], b[16384]; bool k; {} }}", "k ? a : b;".repeat(n));
        let (fits, over) = if for_translation { (3, 4) } else { (31, 32) };
        for body in [arrays(over), temporaries(over - 2)] {
            let error = build(&body).unwrap_err();
            assert!(error.contains("cell limit"), "{over} -> {error}");
        }
        build(&arrays(fits)).unwrap();
        build(&temporaries(fits - 2)).unwrap();
        for body in [
            "struct S { float x[]; }; void main(){}",
            "uniform U { float x; } u[]; void main(){}",
            "float[] f(); void main(){}",
            "void f(float x[]); void main(){}",
        ] {
            assert!(build(body).is_err(), "{body}");
        }
    }
}

#[test]
fn long_plain_shaders_and_large_arrays_compile_as_in_chrome() {
    // All of these compile in Chrome 159.
    let locals: String = (0..8000).map(|i| format!("vec4 v{i} = u * {}.; c += v{i};\n", i % 7)).collect();
    let matrices: String = (0..4000).map(|i| format!("mat4 v{i} = mat4(u.x + {}.); c += v{i}[1];\n", i % 7)).collect();
    let arrays: String = (0..64).map(|i| format!("vec4 a{i}[1024]; a{i}[int(u.x)] = u; c += a{i}[int(u.y)];\n")).collect();
    for body in [locals, matrices, arrays] {
        let source = es3(&format!("uniform vec4 u; void main(){{ vec4 c = u; {body} o = c; }}"));
        if let Err(error) = compile(&source, false, 300, &Limits::default()) {
            panic!("{error}");
        }
    }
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

/// Values the IR optimizer must keep when it forwards writes and propagates
/// copies: self-referencing updates, swaps through temporaries, loop-carried
/// values and overlapping swizzles.
#[test]
fn optimized_code_keeps_aliasing_semantics() {
    let cases: [(&str, [f32; 4]); 6] = [
        ("vec3 v = vec3(1.0, 2.0, 3.0); v = v.yzx + v; o = vec4(v, 1.0);", [3.0, 5.0, 4.0, 1.0]),
        ("float s = 2.0; vec3 v = vec3(1.0); v = s * v; s = s + v.x; o = vec4(v, s);", [2.0, 2.0, 2.0, 4.0]),
        ("float a = 1.0, b = 0.0; for (int i = 0; i < 3; i++) { float t = a; a = a + b; b = t; } o = vec4(a, b, 0.0, 1.0);", [3.0, 2.0, 0.0, 1.0]),
        ("vec2 p = vec2(1.0, 2.0); if (p.x < p.y) { float t = p.x; p.x = p.y; p.y = t; } o = vec4(p, 0.0, 1.0);", [2.0, 1.0, 0.0, 1.0]),
        ("vec4 v = vec4(1.0, 2.0, 3.0, 4.0); v.yzw = v.xyz; o = v;", [1.0, 1.0, 2.0, 3.0]),
        ("float c = 1.0; float r = c > 0.5 ? c + 1.0 : c - 1.0; vec2 q = vec2(r); q.x = q.y * 3.0; o = vec4(r, q, 1.0);", [2.0, 6.0, 2.0, 1.0]),
    ];
    for (body, expected) in cases {
        assert_eq!(run_frag(&es3(&format!("void main() {{ {body} }}"))), expected, "{body}");
    }
}

/// Function parameters are copied in and out around calls; copies of
/// variables must not be read after the variable changes.
#[test]
fn optimized_code_reads_variables_before_they_change() {
    let v = run_frag(&es3(
        "void bump(inout vec2 p) { p += vec2(1.0, 10.0); }
         float g = 1.0;
         float next() { g = g * 2.0; return g; }
         void main() { vec2 p = vec2(0.0); vec2 before = p; bump(p); float a = g; float b = next(); o = vec4(before.x, p.y, a, b + g); }",
    ));
    assert_eq!(v, [0.0, 10.0, 1.0, 4.0]);
}

use crate::alloc_count as allocation;

#[test]
fn running_a_shader_does_not_allocate() {
    let src = es3("float f(float x) { return x * 2.0; } void main() { o = vec4(f(1.0), f(f(2.0)), 0.5, 1.0); }");
    let c = compile(&src, false, 300, &Limits::default()).unwrap();
    let mut mem = c.memory();
    assert_eq!(c.run(&mut mem, &exec::NoTextures), Outcome::Done);
    let before = allocation::count();
    for _ in 0..10 {
        c.run(&mut mem, &exec::NoTextures);
    }
    assert_eq!(allocation::count() - before, 0, "glsl::exec::run allocated on the heap");
}

#[test]
fn structures_nest_four_deep_and_no_more() {
    let chain = |n: usize, body: &str| {
        let mut s = String::from("struct S1 { float a; };");
        for i in 2..=n {
            s.push_str(&format!("struct S{i} {{ S{} a; S{} b; }};", i - 1, i - 1));
        }
        es3(&format!("{s} {body}"))
    };
    assert_eq!(run_frag(&chain(4, "void main() { S4 v; o = vec4(v.a.b.a.a + 1.0); }")), [1.0; 4]);
    fails(&chain(5, "void main() { o = vec4(0.0); }"), 300);
    // Forty levels used to compile, and to take 2^40 steps to translate.
    fails(&chain(40, "void main() { S40 v; o = vec4(0.0); }"), 300);
    let one = "precision mediump float; struct A{float x;}; struct B{A a;}; struct C{B b;}; struct D{C c;}; struct E{D d;}; void main(){ gl_FragColor = vec4(1.0); }";
    fails(one, 100);
}

#[test]
fn a_texture_offset_must_be_constant_even_when_followed_by_bias() {
    let shader = |offset: &str, bias: &str| es3(&format!(
        "uniform sampler2D s; uniform ivec2 delta; uniform float b;
         void main() {{ o = textureOffset(s, vec2(0.0), {offset}, {bias}); }}"
    ));
    let limits = Limits { for_translation: true, ..Limits::default() };
    compile(&shader("ivec2(-8, 7)", "b"), false, 300, &limits).unwrap();
    for offset in ["delta", "ivec2(-9, 0)", "ivec2(0, 8)"] {
        let e = compile(&shader(offset, "0.0"), false, 300, &limits).unwrap_err();
        assert!(e.contains("texel offset"), "{e}");
    }
}

#[test]
fn nesting_is_limited() {
    on_service_stack(check_nesting);
}

fn check_nesting() {
    let verdict = |src: String| compile(&src, false, 300, &Limits::default()).map(drop);
    let shapes: [fn(usize) -> String; 16] = [
        |n| format!("o = vec4({}1.0{});", "(".repeat(n), ")".repeat(n)),
        |n| format!("float x = o.x{}; o = vec4(x);", " + o.x".repeat(n)),
        |n| format!("float x = 1.0{}; o = vec4(x);", " * 1.0".repeat(n)),
        |n| format!("o = vec4({}o.x);", "- ".repeat(n)),
        |n| format!("o = vec4({}o.x{});", "abs(".repeat(n), ")".repeat(n)),
        |n| format!("o = vec4({}o.x);", "o.x > 0.0 ? 1.0 : ".repeat(n)),
        |n| format!("float x; {}1.0; o = vec4(x);", "x = ".repeat(n)),
        |n| format!("o = o{};", ".xyzw".repeat(n)),
        |n| format!("float x = (o.x{}); o = vec4(x);", ", o.x".repeat(n)),
        |n| format!("{}o = vec4(1.0);{}", "{ ".repeat(n), " }".repeat(n)),
        |n| format!("{}o = vec4(1.0);", "if (o.x > 0.0) ".repeat(n)),
        |n| format!("{}o = vec4(1.0);", "if (o.x > 0.0) {} else ".repeat(n)),
        |n| format!("{}o = vec4(1.0);{}", "while (false) { ".repeat(n), " }".repeat(n)),
        |n| format!("{}o = vec4(1.0);{}", "switch (1) { case 1: ".repeat(n), " }".repeat(n)),
        |n| format!("o = vec4({}1.0{});", "1.0 + (".repeat(n), ")".repeat(n)),
        |n| format!("o = vec4({}o.x{});", "float(".repeat(n), ")".repeat(n)),
    ];
    for (i, shape) in shapes.iter().enumerate() {
        let src = |n| es3(&format!("void main() {{ {} }}", shape(n)));
        assert_eq!(verdict(src(200)), Ok(()), "shape {i}");
        for n in [600, 6_000] {
            let e = verdict(src(n)).unwrap_err();
            assert!(e.contains("too deeply"), "shape {i} at {n}: {e}");
        }
    }
    // A short chain after a tall operand, over and over, is tall too.
    let mut e = String::from("o.x");
    for _ in 0..40 {
        e = format!("({e}){}", " + o.x".repeat(40));
    }
    assert!(verdict(es3(&format!("void main() {{ o = vec4({e}); }}"))).unwrap_err().contains("too deeply"));
    // Constants are folded by walking them.
    let e = verdict(es3(&format!("const float k = 1.0{}; void main() {{ o = vec4(k); }}", " + 1.0".repeat(20_000))));
    assert!(e.unwrap_err().contains("too deeply"));
}

#[test]
fn checking_calls_uses_an_explicit_stack() {
    // Declarations in caller-first order force a single deep traversal.
    let mut s = String::new();
    for i in 0..3000 {
        s.push_str(&format!("float f{i}();"));
    }
    for i in 0..2999 {
        s.push_str(&format!("float f{i}() {{ return f{}(); }}", i + 1));
    }
    for (tail, cycle) in [("1.0", false), ("f0()", true)] {
        let src = es3(&format!("{s} float f2999() {{ return {tail}; }} void main() {{ o = vec4(f0()); }}"));
        let result = compile(&src, false, 300, &Limits::default()).map(drop);
        if cycle {
            assert!(result.unwrap_err().contains("recursive function calls"));
        } else {
            assert_eq!(result, Ok(()));
        }
    }
}

#[test]
fn constants_cost_what_they_are_and_not_what_came_before() {
    // Each would have paid for every variable before it: 50 million cells.
    let mut source = String::from("precision mediump float;\n");
    for i in 0..10_000 {
        source.push_str(&format!("const float a{i}={i}.+1.;\n"));
    }
    source.push_str("void main(){gl_FragColor=vec4(a9999);}");
    let compiled = compile(&source, false, 100, &Limits::default()).unwrap();
    let mut mem = compiled.memory();
    compiled.run(&mut mem, &exec::NoTextures);
    let at = compiled.builtin("gl_FragColor").unwrap() as usize;
    assert_eq!(f32::from_bits(mem[at]), 10_000.0);
}

#[test]
fn a_long_constant_is_kept_once_and_its_use_in_constants_is_limited() {
    let array = |n: usize| format!("#version 300 es\nprecision highp float;out vec4 o;const float a[{n}]=float[{n}]({});\n", vec!["2."; n].join(","));
    let mentions = |n: usize, times: usize| {
        let sum = vec!["o.x+=a[int(gl_FragCoord.x)];"; times].concat();
        compile(&format!("{}void main(){{o=vec4(0.);{sum}}}", array(n)), false, 300, &Limits::default()).unwrap()
    };
    let (few, many) = (mentions(1000, 1), mentions(1000, 500));
    assert!(many.program.init.len() < few.program.init.len() + 20_000, "{}", many.program.init.len());
    let mut mem = many.memory();
    many.run(&mut mem, &exec::NoTextures);
    assert_eq!(f32::from_bits(mem[many.find("o").unwrap().addr as usize]), 1000.0);
    // Folding still has to hold the array to look into it: that has an end,
    // the same on both sides of a connection.
    let folds = |times: usize| {
        let consts: String = (0..times).map(|i| format!("const float b{i}=a[{i}%4000];\n")).collect();
        compile(&format!("{}{consts}void main(){{o=vec4(b0);}}", array(4000)), false, 300, &Limits::default())
    };
    assert!(folds(1000).is_ok());
    let error = folds(8_000).unwrap_err();
    assert!(error.contains("could not be evaluated"), "{error}");
}

#[test]
fn the_short_way_to_the_size_of_a_type_agrees_with_the_checked_one() {
    use types::{Scalar, Type};
    let vectors = (1..=4).map(|n| Type::vector(Scalar::Float, n));
    let matrices = (2..=4).flat_map(|c| (2..=4).map(move |r| Type::matrix(c, r)));
    for plain in vectors.chain(matrices).chain([Type::VOID]) {
        for array in [None, Some(1), Some(7), Some(u32::MAX)] {
            let t = Type { array, ..plain.clone() };
            assert_eq!(Some(t.cells()), t.checked_cells(), "{t:?}");
        }
    }
}
