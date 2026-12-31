# Experimental software WebGL1 and WebGL2

RabbitHole exposes `canvas.getContext('webgl')`, its `experimental-webgl` alias,
and `getContext('webgl2')`. They use RabbitHole's own Rust shader compiler and
interpreter, homogeneous clipper and rasterizer in `crates/webgl`. JavaScript
commands produce actual drawing-buffer pixels, present through canvas and support
`readPixels`. No GPU driver, external shader compiler or embedded browser engine
is involved.

WebGL is experimental. It is not a conformant implementation, and a successful
context creation does not mean an arbitrary WebGL application runs. Three.js
timings for a few three.js materials are recorded (see
[Conformance record](#conformance-record)), but Three.js compatibility has not been established.
Canvas 2D, WebGL1 and WebGL2 contexts remain mutually exclusive on a canvas.
WebGL2 has a distinct JavaScript interface and context state; selecting a shader
language version alone does not turn a WebGL1 context into WebGL2.

`getSupportedExtensions` and `getExtension` (names match case-insensitively)
return, from `crates/script/src/js/webgl.js:257`:

- both versions: `WEBGL_debug_renderer_info`, `EXT_texture_filter_anisotropic`
  (the parameter is stored; sampling is not anisotropic),
  `OES_texture_float_linear`;
- WebGL2 also `EXT_color_buffer_float` and `EXT_float_blend`;
- WebGL1 also `OES_standard_derivatives`, `EXT_shader_texture_lod`,
  `EXT_frag_depth`, `WEBGL_draw_buffers`, `OES_element_index_uint`, `OES_vertex_array_object`,
  `ANGLE_instanced_arrays`, `EXT_blend_minmax`, `WEBGL_depth_texture`,
  `WEBGL_color_buffer_float`, `EXT_color_buffer_half_float`, `EXT_float_blend`,
  `OES_texture_float`, `OES_texture_half_float` and `OES_texture_half_float_linear`.

Compressed-texture and `WEBGL_lose_context` extensions are not exposed. The test
`webgl_clear_context_lock_and_aliases` checks that a WebGL1 context lists 18
extensions, that an unknown name returns null and that
`WEBGL_debug_renderer_info` is case-insensitive.

`WEBGL_draw_buffers` (WebGL1 only) provides `drawBuffersWEBGL`, the
`COLOR_ATTACHMENTi_WEBGL` and `DRAW_BUFFERi_WEBGL` constants (i = 0 to 15),
`MAX_COLOR_ATTACHMENTS_WEBGL` and `MAX_DRAW_BUFFERS_WEBGL` (both 4), and the
shader directive `#extension GL_EXT_draw_buffers`. `gl_FragData[i]` reaches
attachment i and `gl_FragColor` goes to every selected buffer. Tests:
`webgl_draw_buffers_extension_exposes_constants_parameters_and_multiple_render_targets`
(script) and `crates/webgl/tests/draw_buffers_ext.rs` (backend).

`WEBGL_depth_texture` (WebGL1 only) allows `DEPTH_COMPONENT` textures of type
`UNSIGNED_SHORT` or `UNSIGNED_INT` (held as 16 and 24 bits) and `DEPTH_STENCIL`
ones of type `UNSIGNED_INT_24_8_WEBGL`: 2D, level 0, filled by rendering alone.
Shaders read the depth in the red channel. `WEBGL_color_buffer_float` makes
`RGBA`/`FLOAT` textures and `RGBA32F` renderbuffers color-renderable, and
`EXT_color_buffer_half_float` the same with `HALF_FLOAT_OES` and `RGBA16F`.
`OES_texture_float` and `OES_texture_half_float` enable them for the page, as
their specifications say. `RGB` float images are not renderable. Blending into a
32-bit float target needs `EXT_float_blend`, which float textures also enable; on
a GPU that cannot do it the extension is not offered and such a draw is an
`INVALID_OPERATION`. Tests:
`webgl_depth_textures_and_float_targets_come_with_their_extensions` (script) and
`tests/depth_textures.rs` (backend). `every_webgl_extension_offered_works` uses
each extension of a WebGL1 context at least once.

## Evidence convention

Statements below cite code as `file:line` and a test name. "Code-only" means
the code exists but no test exercises it directly, so treat it with more
caution. Paths are relative to `crates/webgl` (`src/`, `tests/`) or
`crates/script/src` for the JavaScript layer. Tests were read, not run, while
this document was revised.

## Supported surface

- Shader compilation and linking with status and logs, program reflection,
  attributes and uniforms (`tests/pixels.rs`, `tests/bool_uniforms.rs`).
- Vertex and index buffers, checked attribute pointers, normalized, integer and
  packed attribute types, buffer updates and deletion.
- Points, lines, line strips and loops, triangles, strips and fans with
  perspective-correct interpolation, clipping, depth test, viewport, scissor and
  color/depth write masks (`tests/pixels.rs`, `points_cover_their_size_and_expose_point_coordinates`,
  `line_strips_and_loops_draw_one_pixel_wide_segments`). Point size is 1 to 64;
  line width is 1.
- RGB and alpha blending with independent factors and equations, constant color
  and source-alpha saturation (`tests/blending.rs`).
- Stencil test and operations (`src/lib.rs:407`, `src/raster.rs:650`) and face
  culling with `frontFace` (`src/raster.rs:307`; `tests/facing.rs` covers
  `gl_FrontFacing`): code-only evidence for stencil and for culling itself.
- Framebuffer objects with up to four color attachments in WebGL2, depth,
  stencil and depth-stencil attachments, `drawBuffers`, `readBuffer` and
  `blitFramebuffer` (see Framebuffers).
- Visible canvas presentation, readback orientation and packing, resize,
  context attributes and context loss on oversized drawing buffers
  (`webgl_readback_orientation_alignment_and_outside_pixels`,
  `webgl_context_loss_on_oversized_resize_is_bounded`).

## Shader language

A WebGL1 context accepts GLSL ES 1.00 and a WebGL2 context also GLSL ES 3.00
(`#version 300 es`). Fragment shaders need a float precision declaration. The
compiler (`src/glsl/front.rs`, `codegen.rs`, `opt.rs`, `exec.rs`) rejects what
it does not support with a diagnostic, and API operations report errors rather
than pretending to render.

| Feature | Evidence |
| --- | --- |
| `for` loops; `while` and `do` only in ES 3.00; `break`, `continue` | `front.rs:1115-1170`; `loops_ints_and_arrays`, `essl1_programs_and_constants` |
| ES 1.00 loops follow Appendix A (constant bounds, index not modified in the body) | `front.rs:1315`; `rejects_invalid_shaders` |
| `switch` (ES 3.00) | `front.rs:1153`; `switch_and_bit_operations` |
| `discard` (fragment shaders) | `front.rs:1190`; code-only |
| Arrays, structs | `loops_ints_and_arrays`, `functions_structs_and_out_parameters` |
| `int` and `uint`, arithmetic and bit operators | `switch_and_bit_operations` |
| User functions, `in`/`out`/`inout`/`const in`, prototypes, overloading | `functions_structs_and_out_parameters`, `tests/user_functions.rs`; prototypes and overloading code-only |
| Recursion rejected | `front.rs:1061`; `recursion_forward_calls_overloads_and_ignored_code_are_rejected` |
| `dFdx`, `dFdy`, `fwidth` (ES 3.00 or `OES_standard_derivatives`) | `builtins.rs:251`; `screen_space_derivatives_of_linear_values` |
| Matrices `mat2`..`mat4`; non-square `matNxM` in ES 3.00 | `types.rs:226-235`; `tests/matrices.rs` (square), non-square code-only |
| Uniform blocks (`std140`) | `front.rs:529`; `uniform_blocks_read_std140_buffer_data` |
| Several fragment outputs by `layout(location=N)` (ES 3.00) | `front.rs:670-724`; `multiple_render_targets_and_cube_faces_receive_their_outputs` |

Built-in functions come from `src/glsl/builtins.rs`: the ES 1.00 math, geometric,
matrix and vector-relational functions, the ES 3.00 additions (hyperbolic
functions, `trunc`, `round`, `roundEven`, `modf`, `isnan`, `isinf`, bit casts,
half-float packing, `outerProduct`, `transpose`, `determinant`, `inverse`),
derivatives and the texture functions. Integer bit-counting built-ins
(`bitCount`, `findLSB` and similar) are not provided. This document gives no
count of built-ins.

Shaders see these limits (`src/glsl/mod.rs:46`): 16 vertex attributes, 256 vertex
and 224 fragment uniform vectors, 8 varying vectors in WebGL1 and 15 in WebGL2,
16 vertex, fragment and combined texture units (the same as `getParameter`),
and 1 draw buffer in WebGL1 (4 with `GL_EXT_draw_buffers`) or 4 in WebGL2. One invocation may
run at most 5,000,000 interpreter steps, shader source is limited to 4 MiB and
identifiers to 256 characters (WebGL1) or 1024 (WebGL2). Tests:
`tests/glsl_limits.rs` (every `gl_Max*` built-in against its `getParameter` value),
`tests/shader_budgets.rs` (a fragment shader above 64 KiB compiles; a twelve-light
material renders), `tests/glsl300.rs`. See [the backend record](../crates/webgl/README.md#glsl).

Scalar `bool` operations include `!`, short-circuiting `&&`/`||`, `^^`, and
equality on matching bool, float, vector or matrix types; `bvec2/3/4` support
constructors, swizzles, comparisons, `any`, `all` and `not`. Boolean attributes,
varyings and fragment outputs are rejected (`src/glsl/front.rs:812-835`). Ternary selection needs a scalar bool
(`tests/conditional.rs`, `tests/control_flow.rs`).

## Uniforms

Scalar `uniform bool` works in both stages and starts false after linking.
`uniform1i(v)` and `uniform1f(v)` set false for zero and true otherwise,
following [OpenGL ES 2.0 section 2.10.4](https://registry.khronos.org/OpenGL/specs/es/2.0/es_full_spec_2.0.pdf).
`getActiveUniform` reports `BOOL`; `getUniform` returns a boolean; wrong-size or
wrong-type setters preserve the value; relinking restores false and invalidates
locations (`tests/bool_uniforms.rs`). Float, vector, integer, unsigned, matrix
and sampler uniforms and arrays of them are accepted by `src/lib.rs:975`.
Boolean vector uniforms and uniform arrays have no positive test: code-only.

Square `mat2`, `mat3` and `mat4` uniforms and locals use column-major storage;
constructors, products and equality follow
[GLSL ES 1.00 sections 5.4.2 and 5.9](https://www.khronos.org/files/opengles_shading_language.pdf)
(`tests/matrices.rs`). `uniformMatrix2fv`, `uniformMatrix3fv` and
`uniformMatrix4fv` reject `transpose=true` in WebGL1 and preserve uniforms after
errors (`tests/matrix_validation.rs`); see
[WebGL uniforms](https://registry.khronos.org/webgl/specs/latest/1.0/#5.14.10).
WebGL2 adds `matNxM` types, `uniformMatrix2x3fv` and related setters, `uniform*ui`,
and `transpose`, `determinant`, `inverse` and `outerProduct` (setters and these
built-ins: code-only).

## Textures

`sampler2D` and `samplerCube`, and in WebGL2 `sampler3D`, `sampler2DArray`, their
integer variants and shadow samplers, are accepted. Sampling implements nearest
and linear filtering, the four mipmapped minification filters, independent
minification and magnification filters, clamp, repeat and mirrored repeat,
implicit and explicit level of detail, and the lookup functions `texture`,
`textureLod`, `textureGrad`, `textureProj`, `textureOffset`, `texelFetch`,
`textureSize`, ES 1.00 `texture2D`/`textureCube` and `EXT_shader_texture_lod`
(`src/glsl/builtins.rs:293-336`, `src/texture.rs:1018`).

There are 16 texture units (`src/texture.rs:11`). The largest texture is 4096
per side (2048 for 3D, 256 layers) within 256 MiB. Uploads accept unsized
WebGL1 formats and, in WebGL2, sized, integer, float, half-float, sRGB and depth
formats (`src/format.rs`), from typed arrays, DOM images, canvases and
`ImageBitmap`, with row length, skip and flip/premultiply unpack parameters.
`texStorage2D/3D`, `generateMipmap` and sampler objects exist. In WebGL1,
non-power-of-two textures need clamp-to-edge for completeness; a texture with a
mipmapped filter and missing levels is incomplete and samples black.

Tests: `tests/textures.rs` (texel values, orientation, wrapping, NPOT),
`tests/linear.rs` (bilinear weights, mixed filters),
`implicit_level_of_detail_selects_mipmaps_by_screen_footprint`,
`tests/wide_targets.rs`, `webgl_textured_quad_reads_real_rgba_and_unpack_transformations`.
Cube, 3D and array sampling, `generateMipmap`, shadow comparison, sampler
objects and `texelFetch` are code-only. Compressed textures are not supported:
`compressedTexImage2D/3D` and the sub-image calls report `INVALID_ENUM`
(`webgl.js:848`, `953`).

## WebGL2 objects

| Feature | State | Evidence |
| --- | --- | --- |
| Vertex array objects | implemented: pointers, enables, element binding, divisors | `tests/vertex_arrays.rs`, `webgl2_vao_switching_captures_element_buffers_and_renders_glsl300_uint32` |
| 32-bit indices, fixed primitive restart (also for points and lines) | implemented | `uint32_indices_validate_alignment_bounds_and_primitive_restart_all_widths`, `primitive_restart_splits_point_and_line_draws` |
| Instancing (`vertexAttribDivisor`, `drawArraysInstanced`, `drawElementsInstanced`, `gl_InstanceID`) | implemented; also through `ANGLE_instanced_arrays` in WebGL1 | `tests/instancing.rs`, `webgl2_instancing_renders_per_instance_attributes_and_uint32_restart` |
| Integer attributes (`vertexAttribIPointer`, `vertexAttribI4*`) | implemented | `webgl.js:956`; code-only |
| Uniform buffer objects | implemented (`bindBufferBase/Range`, block queries) | `uniform_blocks_read_std140_buffer_data` |
| Transform feedback | implemented (separate and interleaved varyings, pause/resume) | `transform_feedback_captures_vertex_outputs` |
| Queries | `ANY_SAMPLES_PASSED`, conservative and transform-feedback primitives written; results ready after the next event-loop turn; no `TIME_ELAPSED` | creation only |
| Sampler objects | implemented, take precedence over texture parameters | creation only |
| Sync objects | `fenceSync` signals after the next event-loop turn | code-only |
| Offset overloads for `bufferData`, `bufferSubData`, `getBufferSubData`, `readPixels` (typed-array offset and pixel pack buffer), `texImage2D` (pixel unpack buffer) and uniform setters | implemented | `webgl2_pixel_buffers_offsets_and_integer_dom_uploads`, `webgl2_npot_repeat_is_versioned_and_offset_overloads_validate` |

Instancing limits per draw (`src/raster.rs:4-8`): 2^20 instances, 4,194,304
evaluated vertex references, 2 Gi weighted work units and 64 MiB of prepared
triangle data; larger draws fail with `OUT_OF_MEMORY` before any pixel changes
(`late_instance_ranges_and_overflow_are_checked_before_any_pixel_changes`,
`instance_work_budget_rejects_the_entire_batch_atomically`,
`thousands_of_small_instances_draw_in_one_call`). WebGL1 has no instancing
without its extension.

## Framebuffers

Framebuffers take textures at any level, cube face or layer, or renderbuffers,
as color attachments (four in WebGL2, one in WebGL1: `src/framebuffer.rs:926`), plus depth, stencil and
depth-stencil attachments. Renderbuffer formats include RGBA8, sRGB, RGB565,
RGBA4, RGB5_A1, R8, RG8, RGB10_A2, depth 16/24/32F, stencil 8 and depth-stencil.
Integer targets and, with `EXT_color_buffer_float`, float targets are renderable
and read back (`src/framebuffer.rs:15`, `84`).
Missing or unallocated attachments, size mismatches and feedback loops are
checked before pixels change. `drawBuffers` writes each fragment output to its
draw buffer and `readBuffer` selects the source; `NONE` suppresses color writes.
`blitFramebuffer` copies color with nearest or linear filtering and depth with
nearest filtering between single-sample images, with flipped or clipped
rectangles and validation before writes. Independent read and draw bindings
exist in WebGL2 only. Offscreen rendering leaves the default drawing buffer
intact and canvas presentation always uses the default buffer. Framebuffer and
renderbuffer objects are capped at 4096 each and renderbuffer storage at 256 MiB.

Tests: `tests/framebuffers.rs`, `tests/blit.rs`, `tests/buffer_selection.rs`,
`tests/wide_targets.rs`, `multiple_render_targets_and_cube_faces_receive_their_outputs`
(one draw writing a 2D texture and a cube face) and the `webgl2_*` framebuffer
script tests.

## Drawing in a GPU process (Android, off by default)

With the system property `debug.rabbithole.webgl_gpu` set to 1, read once per
browser process, WebGL contexts of ordinary windows are drawn by OpenGL ES in a
process of their own. Private windows never use it. Everything else on this page
describes the software renderer, which stays in use everywhere else and takes
over when the GPU process cannot be had.

- The renderer keeps the whole WebGL state without pixels, answers the page and
  sends each command on (`crates/webgl/src/client.rs`). The service runs the same
  state machine again and is the judge: it draws only what that accepts, and ends
  the context when the two disagree (`service.rs`). Our own GLSL front end checks
  every shader and prints it anew for the driver, without the page's text or names
  (`glsl/emit*`).
- The browser starts the service (`GpuService`: its own process, not exported,
  with the browser's user id) and hands each renderer one end of a socket. It sees
  none of what goes through it (`app/src/gui/ipc/gpu.rs`, `gpu_link.rs`).
- Limits, all in `gpu.rs` and `service.rs`: connections and contexts, bytes, work
  per frame, memory of the process, and time without progress. A process that
  breaks one ends itself; contexts are lost, and after repeated losses a site, or
  the session, draws in software.
- Pictures come back through shared memory. A canvas that has presented four
  animation frames in a row is shown one frame late, so the page makes the next
  frame meanwhile. A page waits at most 50 ms for a picture; later ones hold its
  animation frames, not its timers or events. Commands the service has not read
  wait in the renderer, up to 32 MiB. Reading the canvas always gives the frame
  the page drew.
- A page is told of a lost context within about a second, also when it makes no
  call.

Known gaps: uploads over 48 MiB are refused; a draw whose shadow sampler reads a
colour texture is accepted, which Chrome refuses.

## Not supported

- Multisampled rendering. `renderbufferStorageMultisample` accepts up to four
  samples and records the number, but the image has one sample and nothing is
  antialiased; the `antialias` context attribute is always false, and `SAMPLES`
  and `SAMPLE_BUFFERS` return 0 (`src/framebuffer.rs:801`, `webgl.js:623`, `1119`).
  The call has no test.
- Compressed textures (above) and `COMPRESSED_TEXTURE_FORMATS` is empty.
- Extensions not listed above, `TIME_ELAPSED`
  queries, integer bit-manipulation built-ins, WebGPU.
- Full WebGL1/WebGL2 conformance and Three.js compatibility.

## Current limits

Drawing buffers are at most 4096 per axis and 4,194,304 pixels; buffer storage
is 64 MiB; a draw handles at most 4,194,304 vertices (`src/lib.rs:18-24`).
Additional per-draw work budgets apply. See the
[backend record](../crates/webgl/README.md) for the sources.

## Conformance record

These are measurements, not a score of this document's feature list. The last
full run is in the
[0.2.84 compatibility record](benchmarks/compatibility-2026-12-28-v0.2.84.md#webgl-khronos-conformance-suite):
the same suite, revision and machine as the 0.2.61 one below, with the published
0.2.83 beside it. A video now needs a press of the user to start, and the suite
presses nothing, so it gives the result with that rule and with videos allowed:

| | 0.2.84, as users have it | 0.2.84, videos allowed |
| --- | ---: | ---: |
| `conformance` subtests passing | 81,299 / 81,465 (99.8%) | 83,033 / 83,208 (99.8%) |
| `conformance2` subtests passing | 251,601 / 251,757 (99.94%) | 267,575 / 267,666 (99.97%) |
| Pages without failures (of 1,891) | 1,641 | 1,795 |
| Pages not finishing in 30 s | 165 | 9 |

The [0.2.61 compatibility record](benchmarks/compatibility-2026-12-03-v0.2.61.md#webgl-khronos-conformance-suite)
gives the full conditions: KhronosGroup/WebGL `39443210` (5 November 2026),
conformance version 2.0.0 (the `conformance` pages run in a WebGL 2 context),
`deqp` excluded, MacBook Air M5, the `rabbithole` browser in agent mode with
images enabled, 30 s per page, 3 December 2026. The full run used eight pages
in parallel; the 59 pages that did worse than the earlier record were run again
three at a time and the five still worse one at a time, and those results
replace the full-run ones.

| | 0.2.61 `83d3dfa1` |
| --- | ---: |
| `conformance` subtests passing | 80,708 / 80,881 (99.8%) |
| `conformance2` subtests passing | 256,925 / 257,004 (99.97%) |
| Pages without failures (of 1,891) | 1,696 |
| Pages not finishing in 30 s | 97 |

The records between the two are partial, not a re-run: see
[0.2.62](benchmarks/compatibility-2026-12-05-v0.2.62.md) (the pages that did not
finish in 0.2.61, WebGL 2 framebuffer queries) and
[0.2.64](benchmarks/compatibility-2026-12-06-v0.2.64.md) (instance limit). Features
documented above that landed after 0.2.61 are not covered by the 0.2.61
figures.

The `conformance` pages of these records run in a WebGL 2 context, where the
extensions of WebGL 1 are not offered and their pages pass without testing them.
The 52 pages of `conformance/extensions` were therefore run in WebGL 1 contexts
too (`webglVersion=1`, version 1.0.4 of the list, the same revision, M3 Pro, one
page at a time, 31 December 2026), before the version that follows 0.2.87:

| | 0.2.86 | with depth textures, float targets and working vertex arrays |
| --- | ---: | ---: |
| Subtests passing | 2,466 / 3,477 | 4,048 / 4,062 |
| Pages without failures | 36 | 46 |
| Pages not finishing in 30 s | 2 | 2 |

## Validation and local demo

[The original demo](../tests/pages/webgl.html) draws an interpolated triangle
and a nearest-sampled RGBA texture. The
[compositing demo](../tests/pages/webgl-compositing.html) combines bilinear
filtering and alpha blending, and the [WebGL2 demo](../tests/pages/webgl2.html)
uses GLSL 3.00, VAOs and uint32 indices. The
[framebuffer demo](../tests/pages/webgl-framebuffer.html) samples a rendered
texture while preserving a second canvas. The
[joint pipeline demo](../tests/pages/webgl-pipeline.html) renders two indexed
instances into a texture, then presents it alongside the unchanged default
canvas snapshot. The [blit demo](../tests/pages/webgl-blit.html) copies an
offscreen result into the default buffer and presents its pixels on the page.
Backend tests assert pixel values for clipping, interpolation,
depth, blending, textures, math built-ins, user helpers, instancing and invalid operations.
Script tests cover API conversion, resource ownership, readback, context exclusivity,
resize and canvas integration; engine tests verify actual page pixels.
These focused checks complement the existing conformance baselines and do
not constitute a WebGL conformance score.

### Typed selections and vector masks

Scalar-bool ternary selection evaluates one matching float/vector/matrix/bool
alternative while checking types, reflection and execution cost of both.
`bvec2/3/4` locals, helper values, vector comparisons, `any`/`all`/`not`, swizzles
and explicit numeric/bool constructors produce typed masks. Boolean attributes,
varyings and fragment outputs are rejected (`src/glsl/front.rs:812-835`).

Core ESSL precision declarations accept the valid sampler names for their source
version even when that sampler target cannot be used by this backend. Interface
precision is fixed at declaration and shared uniforms must match across stages.
`gl_FrontFacing` reads the projected winding before rasterizer normalization;
`frontFace(CW/CCW)` and its state query are implemented (`tests/facing.rs`), and
`cullFace` culls by facing in `src/raster.rs:307` (code-only; the script test only
checks that `CULL_FACE` can be enabled).
`validateProgram` and `VALIDATE_STATUS` retain a real per-program validation
result, initially false, and an information log; they do not unconditionally
accept a shader or bind a program. See the [bounded backend contract](../crates/webgl/README.md#program-validation-status).
