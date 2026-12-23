//! BufferSource arguments: a buffer or view of another realm is one here
//! too, and a detached one is empty.

use rabbithole_engine::net::Url;
use rabbithole_engine::{Engine, Page, Viewport};

fn result(script: &str) -> String {
    let html = format!("<!doctype html><body><iframe></iframe><script>window.result = 'pending'; onload = async () => {{ {script} }};</script>");
    let mut engine = Engine::new_bundled_fonts_only();
    engine.scripting = true;
    engine.loader.load_scripts = true;
    let mut page: Page = engine.load_html(&html, Url::parse("https://example.test/").unwrap(), Viewport { width: 800.0, height: 600.0 });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        engine.tick(&mut page);
        let result = engine.eval_in_page(&mut page, "window.result");
        if result != "'pending'" || std::time::Instant::now() >= deadline {
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn buffers_of_another_realm_are_buffers() {
    let got = result(r#"
        const f = frames[0], bytes = () => new f.Uint8Array([1, 2, 3, 4]);
        const kind = async (run) => { try { return await run(); } catch (e) { return e.name; } };
        const gzip = async (chunk) => {
            const stream = new CompressionStream('gzip'), writer = stream.writable.getWriter();
            writer.write(chunk).catch(() => {}); writer.close().catch(() => {});
            return (await new Response(stream.readable).arrayBuffer()).byteLength;
        };
        const gl = document.createElement('canvas').getContext('webgl2');
        window.result = [
            bytes().buffer instanceof ArrayBuffer,
            await kind(() => gzip(bytes().buffer)),
            await kind(() => gzip(bytes())),
            await kind(() => { gl.bindBuffer(gl.ARRAY_BUFFER, gl.createBuffer()); gl.bufferData(gl.ARRAY_BUFFER, bytes().buffer, gl.STATIC_DRAW); return gl.getBufferParameter(gl.ARRAY_BUFFER, gl.BUFFER_SIZE); }),
            await kind(() => { const out = new f.Uint8Array(4); gl.clearColor(0, 0, 0, 1); gl.clear(gl.COLOR_BUFFER_BIT); gl.readPixels(0, 0, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, out); return out[3] + '/' + gl.getError(); }),
            await kind(() => { new FontFace('a', bytes().buffer); return 'font'; }),
            await kind(() => indexedDB.cmp(bytes().buffer, new Uint8Array([1, 2, 3, 4]))),
            await kind(() => indexedDB.cmp(bytes(), new Uint8Array([1, 2, 3, 4]))),
            await kind(() => new AudioContext().decodeAudioData(bytes().buffer)),
        ].join();
    "#);
    assert_eq!(got, "'false,24,24,4,255/0,font,0,0,EncodingError'");
}

#[test]
fn a_detached_buffer_source_is_empty() {
    let got = result(r#"
        const view = new Uint8Array([1, 2, 3, 4]), buffer = view.buffer;
        buffer.transfer();
        const kind = async (run) => { try { return await run(); } catch (e) { return e.name; } };
        const gzip = async (chunk) => {
            const stream = new CompressionStream('gzip'), writer = stream.writable.getWriter();
            writer.write(chunk).catch(() => {}); writer.close().catch(() => {});
            return (await new Response(stream.readable).arrayBuffer()).byteLength;
        };
        window.result = [
            await kind(() => new Blob([view, buffer, 'x']).size),
            await kind(async () => (await new Response(view).text()).length),
            await kind(async () => (await new Request('/', { method: 'POST', body: buffer }).text()).length),
            await kind(async () => (await gzip(view)) === (await gzip(new Uint8Array(0)))),
            await kind(() => new AudioContext().decodeAudioData(buffer)),
        ].join();
    "#);
    assert_eq!(got, "'1,0,0,true,DataCloneError'");
}
