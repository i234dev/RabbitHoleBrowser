# Experimental software WebGL backend

This is an experimental software renderer, not a conformant WebGL
implementation. It uses RabbitHole's own Rust shader evaluator, homogeneous clipper and
triangle rasterizer. There is no GPU driver, ANGLE, browser engine or external
shader compiler dependency.

The API follows [Khronos WebGL 1](https://registry.khronos.org/webgl/specs/1.0/)
and [WebGL 2](https://registry.khronos.org/webgl/specs/latest/2.0/) with the
GLSL ES 1.00 and 3.00 language specifications for the implemented subset.
Unsupported shader constructs fail compilation with a diagnostic; unsupported
operations must be rejected by the bindings instead of reporting fake success.

## Implemented

- RGBA8 drawing buffer and floating-point depth buffer, initialized to transparent
  black and depth 1. `resize` clears them and preserves all GL state, including
  viewport and scissor, as required by WebGL's viewport rules.
- Clear color/depth/stencil, viewport, scissor, color/depth write masks and all
  eight depth comparisons. Clear obeys the scissor and write masks, independently
  of viewport. Stencil test state (`src/lib.rs:407`, `src/raster.rs:650`) and
  face culling (`src/raster.rs:307`) are implemented but have no pixel
  regression test of their own: code-only evidence.
- Core WebGL1 blending: independent RGB/alpha factors and add/subtract/reverse
  equations, constant blend color, source-alpha saturation and atomic invalid-state
  rejection. Blending uses raw normalized RGBA before color write masks; clear
  bypasses blending. RGB-only canvas buffers use destination alpha one.
- Vertex/index buffers with zero-initialized storage, sub-data updates, checked
  captured attribute pointers, and actual deletion. Attributes accept float,
  signed/unsigned bytes and shorts, including normalized conversions; disabled
  arrays use constant attribute values with `(0, 0, 0, 1)` defaults.
- Draw arrays/elements for points, lines, line strips, line loops, triangles,
  triangle strips and triangle fans (point size 1 to 64, line width 1). Index
  formats are unsigned byte/short and, in WebGL2, unsigned int. Ranges are
  checked before drawing. Homogeneous clipping covers all six clip planes, varying interpolation
  is perspective-correct, depth is interpolated in window space, and a consistent
  half-open edge rule prevents shared-edge holes or double coverage.
- Shader objects, compile status/logs, program linking, active attribute locations,
  uniforms and deferred deletion of attached shaders/current programs.
- Raw RGBA `read_pixels` in lower-left GL order; out-of-buffer pixels are zero.
  `framebuffer_rgba` exposes top-left rows for presentation. Color channels are
  raw shader outputs; canvas context attributes determine how the compositor
  interprets alpha. Blending uses raw RGBA; no implicit canvas premultiplication is performed here.

## GLSL

Both shader versions go through one front end in `src/glsl`: the
[preprocessor](../../docs/glsl-preprocessor.md), a parser and type checker
(`front.rs`), lowering to a register-free instruction list (`codegen.rs`), an
IR optimizer (`opt.rs`) and an interpreter (`exec.rs`). Every variable has a
static address because recursion is rejected. A WebGL1 context accepts GLSL ES
1.00; a WebGL2 context also accepts GLSL ES 3.00 (`#version 300 es`). Unsupported
or invalid constructs fail compilation with a diagnostic.

Accepted constructs, with the evidence for each (tests in `tests/` or
`src/glsl/tests.rs`; "code-only" means no test exercises it directly):

| Feature | Code | Test |
| --- | --- | --- |
| `for` loops (ES 1.00: Appendix A form only); `while`, `do` (ES 3.00 only); `break`, `continue` | `front.rs:1115-1170`, `1298` | `loops_ints_and_arrays`, `essl1_programs_and_constants`, `rejects_invalid_shaders` |
| `switch` (ES 3.00) | `front.rs:1153` | `switch_and_bit_operations` |
| `discard` (fragment only) | `front.rs:1190` | code-only |
| One-dimensional arrays, `.length()`, structs | `types.rs`, `front.rs:364` | `loops_ints_and_arrays`, `integer_literal_and_constant_folding`, `functions_structs_and_out_parameters` |
| `int` and `uint` types, arithmetic and bit operators | `types.rs:8` | `loops_ints_and_arrays`, `switch_and_bit_operations` |
| User functions with `in`, `out`, `inout` and `const in` parameters | `front.rs:975-1060` | `functions_structs_and_out_parameters`, `tests/user_functions.rs` |
| Prototypes and overloading by parameter list | `front.rs:975-1030` | code-only |
| Recursion rejected | `front.rs:1061` | `recursion_forward_calls_overloads_and_ignored_code_are_rejected`, `rejects_invalid_shaders` |
| `dFdx`, `dFdy`, `fwidth` (ES 3.00, or `OES_standard_derivatives`) | `builtins.rs:251` | `screen_space_derivatives_of_linear_values`, `derivatives_are_continuous_across_parallel_bands` |
| Square matrices, and in ES 3.00 non-square `matNxM` | `types.rs:226-235` | `matrices_and_swizzles`, `tests/matrices.rs` (square only) |
| Uniform blocks (`layout(std140)`) | `front.rs:529` | `uniform_blocks_read_std140_buffer_data` |
| Several fragment outputs through `layout(location=N)` (ES 3.00; `gl_FragData` in ES 1.00 has one entry) | `front.rs:328`, `670-724` | `multiple_render_targets_and_cube_faces_receive_their_outputs` |
| `gl_PointSize`, `gl_PointCoord`; in ES 3.00 `gl_VertexID`, `gl_InstanceID`, `gl_FragDepth`; in ES 1.00 `gl_FragDepthEXT` with `EXT_frag_depth` | `front.rs:312-326` | `instancing_is_webgl2_only_and_integer_instance_builtin_is_rejected` (compiles `gl_InstanceID`), `points_cover_their_size_and_expose_point_coordinates` |

The built-in function set is resolved in `builtins.rs`: the ES 1.00 angle,
exponential, common, geometric, matrix and vector-relational functions; the
ES 3.00 additions (`sinh` family, `trunc`, `round`, `roundEven`, `modf`,
`isnan`, `isinf`, float/integer bit casts, `pack*`/`unpack*2x16`, `outerProduct`,
`transpose`, `determinant`, `inverse`); derivatives; and the texture functions
listed below. Integer bit-manipulation built-ins such as `bitCount` or
`findLSB` are not provided. No count of built-ins is claimed here.

Other rules that tests cover: fragment shaders need an explicit float
precision (a precision-less literal-only fragment shader compiles); declarations
without an initializer are zero; uniforms are read-only; scalar `bool`
operators short-circuit; boolean varyings and attributes are rejected;
default precision declarations follow the ESSL 1.00 and 3.00 type names
(`tests/precision_declarations.rs`); the preprocessor is covered by
`tests/preprocessor.rs`. One shader invocation may run at most 5,000,000
interpreter steps (`src/glsl/mod.rs:115`). Source text is limited to 4 MiB
(`src/lib.rs:22`) and identifiers to 256 characters (WebGL1) or 1024 (WebGL2).
`tests/shader_budgets.rs` compiles a fragment shader above 64 KiB and renders
a twelve-light material.

Limits visible to shaders (`src/glsl/mod.rs:46`): 16 vertex attributes, 256
vertex and 224 fragment uniform vectors with column packing, 8 varying vectors
in WebGL1 and 15 in WebGL2, 16 vertex, fragment and combined texture units
(all taken from `MAX_TEXTURE_UNITS`, so `gl_MaxCombinedTextureImageUnits` and
`getParameter(MAX_COMBINED_TEXTURE_IMAGE_UNITS)` agree), and 1 draw buffer in
WebGL1 or 4 in WebGL2. WebGL2 also gives `gl_MaxVertexOutputVectors` 16,
`gl_MaxFragmentInputVectors` 15 and a texel offset range of -8 to 7, matching
`MAX_VERTEX_OUTPUT_COMPONENTS` (64), `MAX_FRAGMENT_INPUT_COMPONENTS` (60) and
`MIN`/`MAX_PROGRAM_TEXEL_OFFSET`. `tests/glsl_limits.rs` renders shaders that
compare every built-in with these values in both context versions, and the
script test `webgl_shader_limits_match_get_parameter` compares them with
`getParameter`.

### WEBGL_draw_buffers (WebGL1)

After `enable_extension("WEBGL_draw_buffers")` a WebGL1 context accepts
`draw_buffers` and `COLOR_ATTACHMENT1`–`3` (`src/framebuffer.rs`), and
fragment shaders may use `#extension GL_EXT_draw_buffers : require|enable`
(`src/glsl/mod.rs`). The directive makes `gl_MaxDrawBuffers` and the size of
`gl_FragData` 4; without it both stay 1, and `require` fails to compile. The
macro `GL_EXT_draw_buffers` (like the other supported shader extension names)
is defined only for contexts that enabled the extension. `gl_FragData[i]` is
written to draw buffer i, and `gl_FragColor` is broadcast to every draw buffer
(`src/program.rs`). Default framebuffer selections other than `BACK` or `NONE`,
and entries other than `COLOR_ATTACHMENTi` or `NONE` for an object, are
`INVALID_OPERATION`. Tests: `tests/draw_buffers_ext.rs` (four render targets
read back with distinct colors, `NONE` entries left untouched, broadcast,
selection errors, compile failures without the extension).

## Uniforms

`uniform` of float, int, uint, bool, vector, matrix (including non-square in
WebGL2) and sampler types, and arrays of them, are accepted
(`src/lib.rs:975`, `src/program.rs:135`). Scalar `bool` uniforms have tests
(`tests/bool_uniforms.rs`): zero is false, any other value true, reflection
reports `BOOL`, `getUniform` returns a boolean, relinking restores false.
Boolean vector uniforms (`BOOL_VEC2..4`) and uniform arrays have implementation
but no positive test (code-only). Setters with a mismatched component width or
type fail atomically (`tests/uniform_families.rs`, `tests/uniform_validation.rs`).
WebGL1 matrix setters reject `transpose=true` (`tests/matrix_validation.rs`); WebGL2 accepts it (`src/lib.rs:1048`, code-only).

## Textures

Sampler types are `sampler2D`, `samplerCube`, and in ES 3.00 `sampler3D`,
`sampler2DArray`, their `isampler`/`usampler` variants and the shadow samplers
(`types.rs:228-251`). Sampling covers nearest and linear filters, the four
mipmapped minification filters, mixed minification/magnification filters,
clamp/repeat/mirror wrapping, implicit and explicit level of detail,
`texture`, `textureLod`, `textureGrad`, `textureProj`, `textureOffset`,
`texelFetch`, `textureSize`, the ES 1.00 `texture2D`/`textureCube` family and
`EXT_shader_texture_lod` (`builtins.rs:293-336`, `texture.rs:1018`).
Texture storage is 16 texture units (`texture.rs:11`), up to 4096 per side
(2048 for 3D, 256 array layers) and 256 MiB total. Upload formats cover
unsized WebGL1 formats and the WebGL2 sized, integer, float, half-float, sRGB
and depth formats (`format.rs`); `texStorage2D/3D`, `generateMipmap`,
`copyTexImage2D`, `copyTexSubImage` and sampler objects (`texture.rs:1215`)
exist.

Evidence: `tests/textures.rs` (2D texel values, wrapping, NPOT completeness),
`tests/linear.rs` (bilinear weights and mixed filters),
`implicit_level_of_detail_selects_mipmaps_by_screen_footprint` (mipmap
selection), `tests/wide_targets.rs` (integer and float render targets).
Cube, 3D and array sampling, `generateMipmap`, shadow comparison, sampler
objects and `texelFetch` are code-only. `TEXTURE_MAX_ANISOTROPY_EXT` is stored
and queried but sampling is not anisotropic. Compressed textures are not
supported: `compressedTexImage2D/3D` report `INVALID_ENUM`
(`webgl.js:848`, `953`) and `COMPRESSED_TEXTURE_FORMATS` is empty.

## WebGL2 objects

`tests/vertex_arrays.rs` and the script tests cover vertex array objects with
captured pointers and element bindings, 32-bit indices, and fixed primitive
restart (which also applies to point and line draws). Integer attributes
(`vertexAttribIPointer`, `vertexAttribI4*`), instancing (`vertexAttribDivisor`,
`drawArraysInstanced`, `drawElementsInstanced`, `gl_InstanceID`), uniform buffer
objects, transform feedback, occlusion and transform-feedback queries, sampler
objects and sync objects exist in `crates/script/src/js/webgl.js` and this
crate. Evidence:

| Object | Code | Test |
| --- | --- | --- |
| Instancing | `src/raster.rs:192`, `webgl.js:870` | `tests/instancing.rs` (all), 4096 instances in one call |
| Uniform buffer objects | `front.rs:529`, `webgl.js:1050` | `uniform_blocks_read_std140_buffer_data` |
| Transform feedback | `src/lib.rs:1207` | `transform_feedback_captures_vertex_outputs` |
| Queries (`ANY_SAMPLES_PASSED`, conservative, feedback primitives) | `webgl.js:1009-1033` | creation only (`webgl2_interfaces_queries_and_context_selection_are_independent`) |
| Sampler objects | `src/texture.rs:1215` | creation only (same test) |
| Sync objects | `webgl.js:1035` | code-only |
| `TIME_ELAPSED` queries | not supported | |

Query results and sync signals become available after control returns to the
event loop; sync objects are always signaled by then.

Offset and range overloads exist for `bufferData`, `bufferSubData`,
`getBufferSubData`, `readPixels` (typed-array offset and pixel pack buffer),
`texImage2D` (pixel unpack buffer offset) and the uniform setters
(`webgl.js:904-960`); tested by `webgl2_pixel_buffers_offsets_and_integer_dom_uploads`
and `webgl2_npot_repeat_is_versioned_and_offset_overloads_validate`.

## Instancing

Divisors belong to the bound VAO; generic constant attributes remain
context-global; non-instanced draws use instance zero. Limits per draw
(`src/raster.rs:4-8`): 2^20 instances, 4,194,304 evaluated vertex references,
2 Gi weighted work units and 64 MiB of prepared triangle data; draws beyond
them fail with `OUT_OF_MEMORY` before any pixel changes
(`late_instance_ranges_and_overflow_are_checked_before_any_pixel_changes`,
`instance_work_budget_rejects_the_entire_batch_atomically`). WebGL1 exposes
instancing only through `ANGLE_instanced_arrays`.

## Framebuffers

Framebuffer objects have up to four color attachment points (WebGL2; one in
WebGL1), taking textures at any level, cube face or layer, or renderbuffers,
plus depth, stencil and depth-stencil attachments
(`src/framebuffer.rs:15`, `renderbuffer_bits` at `framebuffer.rs:84`).
Renderbuffer formats include RGBA8, sRGB, RGB565, RGBA4, RGB5_A1, R8, RG8,
RGB10_A2, depth 16/24/32F, stencil 8 and depth-stencil; integer formats and
(with `EXT_color_buffer_float`) float formats are color-renderable.
Missing or unallocated attachments, size mismatches and feedback loops are
checked before pixels change. `drawBuffers` and `readBuffer` select outputs;
`NONE` suppresses color writes. `blitFramebuffer` copies color (nearest or
linear) and nearest depth between single-sample images.

Evidence: `tests/framebuffers.rs`, `tests/blit.rs`, `tests/buffer_selection.rs`,
`tests/wide_targets.rs`, and `multiple_render_targets_and_cube_faces_receive_their_outputs`
for two color attachments (a 2D texture and a cube face) written by one draw.
Limits: 4096 framebuffer and 4096 renderbuffer objects, renderbuffer storage
256 MiB (`framebuffer.rs:13-14`).

Multisampling is not supported. `renderbufferStorageMultisample` accepts up to
four samples and records the count, but the image has one sample and rasterization
never antialiases; `antialias` is always false, `SAMPLES` and `SAMPLE_BUFFERS`
return 0 (`webgl.js:623`, `1119`). This path has no test.

## Limits

Maximum dimension 4096; 4,194,304 framebuffer and readback pixels; 16 vertex
attributes; 64 MiB total buffer storage; at most 4,194,304 vertices per draw
(`src/lib.rs:18-24`). Draws also carry a work budget, checked before pixels
change. The limits keep software rendering bounded and are not a conformance
claim.

`cargo test -p rabbithole-webgl` checks pixel values for rasterization,
depth, blending, textures, shaders, framebuffers and instancing; browser
bindings have integration tests in `crates/script` and `crates/engine/tests`.
These tests were not run while updating this document.

## Backend GLSL version mode

`Context::new` permits GLSL ES 1.00 only. `Context::new_with_glsl_version(w, h,
max_version)` accepts 100 or 300 as the maximum source-language version for a
WebGL1-style context, and `Context::new_webgl2` selects the WebGL2 context
version with 300. A program cannot link stages of different versions, and a
version-300 source cannot use `attribute`, `varying`, `gl_FragColor` or
`texture2D`. Without `layout(location)`, two fragment outputs alias location 0
and fail (`mrt_and_unsupported_layouts_fail_explicitly`); an explicit location
overrides `bind_attrib_location` and aliased active inputs fail linking
(`tests/glsl300.rs`).

## Program validation status

`VALIDATE_STATUS` is a native boolean, initially false, recording the last
explicit `validateProgram`. Linking does not replace it. Validation checks
that a linked executable exists and checks sampler counts and unit ranges; it
updates the program log without binding the program
(`tests/precision_declarations.rs::validation_is_historical_per_program_and_rejects_excess_active_samplers`).
This is not a conformance claim.
