//! HTMLMediaElement / MediaSource tests against the real pipeline with
//! the null audio sink.

use crate::tests::{run, setup, MockEnv};
use crate::ScriptHost;
use std::time::{Duration, Instant};

fn null_audio() {
    std::env::set_var("RH_AUDIO", "null");
    // The pipeline tests start video without a tap; the blocking policy has
    // its own tests (`blocked_video_setup`).
    crate::set_autoplay_allowed(true);
}

/// Run the event loop in real time until `cond` (a JS expression) is
/// true or `secs` pass; returns the final value of `out` (a JS expression).
fn pump(env: &mut MockEnv, host: &mut ScriptHost, secs: f64, cond: &str, out: &str) -> String {
    let start = Instant::now();
    // Monotonic across calls.
    let base = env.now.max(1000.0);
    loop {
        let now = base + start.elapsed().as_secs_f64() * 1000.0;
        env.now = now;
        host.run_timers(env, now);
        host.run_jobs(env);
        if host.eval_for_console(env, &format!("!!({cond})")) == "true" || start.elapsed().as_secs_f64() > secs {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    host.eval_for_console(env, out)
}

const WAV_JS: &str = r#"
function wav(seconds, rate) {
  const n = Math.floor(seconds * rate);
  const buf = new ArrayBuffer(44 + n * 2);
  const v = new DataView(buf);
  const str = (o, s) => { for (let i = 0; i < s.length; i++) v.setUint8(o + i, s.charCodeAt(i)); };
  str(0, 'RIFF'); v.setUint32(4, 36 + n * 2, true); str(8, 'WAVE'); str(12, 'fmt ');
  v.setUint32(16, 16, true); v.setUint16(20, 1, true); v.setUint16(22, 1, true); v.setUint32(24, rate, true);
  v.setUint32(28, rate * 2, true); v.setUint16(32, 2, true); v.setUint16(34, 16, true); str(36, 'data'); v.setUint32(40, n * 2, true);
  for (let i = 0; i < n; i++) v.setInt16(44 + i * 2, Math.round(8000 * Math.sin(2 * Math.PI * 440 * i / rate)), true);
  return buf;
}
"#;

const EVENTS: &str = "['loadstart','progress','suspend','abort','error','emptied','stalled','loadedmetadata','loadeddata','canplay','canplaythrough','playing','waiting','seeking','seeked','ended','durationchange','timeupdate','play','pause','ratechange','resize','volumechange']";

#[test]
fn audio_element_plays_blob_wav_with_spec_events() {
    null_audio();
    let (mut env, mut host) = setup("<html><body></body></html>");
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        const a = new Audio();
        window.log = [];
        for (const e of {EVENTS}) a.addEventListener(e, () => log.push(e));
        a.muted = true;
        a.src = URL.createObjectURL(new Blob([wav(0.6, 8000)], {{ type: 'audio/wav' }}));
        window.a = a;
        a.play().then(() => log.push('resolved'), (e) => log.push('rejected:' + e.name));
        "#
    ));
    // reachedEnd updates the state synchronously, then queues the terminal
    // events. A timer slice can yield before delivery; await the events too.
    let out = pump(&mut env, &mut host, 30.0, "a.ended && log.includes('ended')", "[a.ended, a.paused, a.readyState, a.networkState, Math.abs(a.currentTime - a.duration) < 0.05, a.duration.toFixed(2), a.played.length].join(',') + '|' + log.filter(e => e !== 'timeupdate' && e !== 'progress').join(',')");
    let (state, events) = out.trim_matches('\'').split_once('|').unwrap();
    assert_eq!(state, "true,true,4,1,true,0.60,1", "{out}");
    let ev: Vec<&str> = events.split(',').collect();
    let pos = |e: &str| ev.iter().position(|x| *x == e).unwrap_or_else(|| panic!("missing {e} in {events}"));
    // Setting src runs the load algorithm, which drops the volumechange
    // queued by the muted change.
    assert!(!ev.contains(&"volumechange"), "{events}");
    assert!(pos("loadstart") < pos("loadedmetadata"));
    assert!(pos("play") < pos("playing"));
    assert!(pos("loadstart") < pos("durationchange") && pos("durationchange") < pos("loadedmetadata"));
    assert!(pos("loadedmetadata") < pos("loadeddata") && pos("loadeddata") < pos("canplay"));
    assert!(pos("canplay") < pos("playing") && pos("playing") < pos("resolved"));
    assert!(pos("canplaythrough") > pos("canplay"));
    assert_eq!(*ev.last().unwrap(), "ended", "{events}");
    assert!(pos("pause") < pos("ended"));
    let errors = env.errors();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn autoplay_policy_seek_and_errors() {
    null_audio();
    let (mut env, mut host) = setup("<html><body><video id=v></video></body></html>");
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        window.log = [];
        const a = document.createElement('audio');
        a.src = URL.createObjectURL(new Blob([wav(2, 8000)], {{ type: 'audio/wav' }}));
        window.a = a;
        log.push('ns:' + a.networkState);
        a.play().then(() => log.push('resolved'), (e) => log.push('rejected:' + e.name));
        a.addEventListener('seeking', () => log.push('seeking'));
        a.addEventListener('seeked', () => log.push('seeked:' + a.currentTime.toFixed(1)));
        const bad = document.createElement('audio');
        bad.addEventListener('error', () => log.push('error:' + bad.error.code + ':' + bad.networkState));
        // (The mock environment's blob URLs are not unique: use data:.)
        bad.src = 'data:audio/wav;base64,' + btoa('not media at all'.repeat(40));
        window.ct = [a.canPlayType('audio/mpeg'), a.canPlayType('audio/ogg; codecs="opus"'), a.canPlayType('video/mp4; codecs="avc1.42E01E"'), a.canPlayType('audio/webm; codecs=vorbis'), a.canPlayType('application/x-foo'),
          MediaSource.isTypeSupported('audio/webm; codecs="opus"'), MediaSource.isTypeSupported('audio/mp4; codecs="mp4a.40.2"'), MediaSource.isTypeSupported('audio/ogg')].join(',');
        "#
    ));
    let out = pump(&mut env, &mut host, 30.0, "a.readyState === 4 && log.some(e => e.startsWith('error'))", "log.join(',') + '|' + [a.networkState, a.readyState, a.currentSrc.slice(0, 5)].join(':') + '|' + ct");
    assert!(out.contains("rejected:NotAllowedError"), "{out}");
    assert!(out.contains("error:4:3"), "{out}");
    // H.264 plays where a decoder is available and advertised (Media
    // Foundation on Windows, AMediaCodec on Android).
    let avc = if rabbithole_media::video::can_decode_video("h264") { "probably" } else { "" };
    assert!(out.ends_with(&format!("|probably,probably,{avc},probably,,true,true,false'")), "{out}");
    run(&mut env, &mut host, "a.currentTime = 1.5; log.push('set:' + a.seeking + ':' + a.readyState);");
    let out = pump(&mut env, &mut host, 30.0, "log.some(e => e.startsWith('seeked'))", "log.join(',') + '|' + a.currentTime.toFixed(1) + '|' + a.seeking + ':' + a.readyState");
    assert!(out.contains("set:true:4,seeking,seeked:1.5"), "{out}");
    assert!(out.ends_with("|1.5|false:4'"), "{out}");
}

#[test]
fn media_source_append_end_of_stream_and_play() {
    null_audio();
    use rabbithole_media::demux::webm::build as wb;
    let toc = [(31u8 << 3) | 0b100];
    let blocks: Vec<(i16, &[u8])> = (0..50).map(|i| ((i * 20) as i16, &toc[..])).collect();
    let init = wb::audio_init("A_OPUS", b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0", 48000.0, 2, None);
    let media = wb::cluster(0, &blocks);
    let (mut env, mut host) = setup("<html><body><audio id=a></audio></body></html>");
    let iv = crate::fetch::make_array_buffer(host.realm(), init);
    host.realm().define_global("INIT", iv);
    let mv = crate::fetch::make_array_buffer(host.realm(), media);
    host.realm().define_global("MEDIA", mv);
    run(&mut env, &mut host, r#"
        window.log = [];
        const a = document.getElementById('a');
        window.a = a;
        a.muted = true;
        const ms = new MediaSource();
        window.ms = ms;
        log.push(ms.readyState);
        ms.addEventListener('sourceopen', () => {
          log.push('sourceopen:' + ms.readyState + ':' + ms.duration);
          const sb = ms.addSourceBuffer('audio/webm; codecs="opus"');
          window.sb = sb;
          for (const e of ['updatestart', 'update', 'updateend']) sb.addEventListener(e, () => log.push(e));
          sb.appendBuffer(INIT);
          sb.addEventListener('updateend', () => {
            if (!window.second) { window.second = true; sb.appendBuffer(new Uint8Array(MEDIA)); }
            else { log.push('buffered:' + sb.buffered.length + ':' + sb.buffered.end(0).toFixed(2)); ms.endOfStream(); log.push(ms.readyState + ':' + ms.duration.toFixed(2)); a.play(); }
          });
        });
        a.addEventListener('ended', () => log.push('ended'));
        a.addEventListener('loadedmetadata', () => log.push('loadedmetadata:' + a.duration));
        a.src = URL.createObjectURL(ms);
    "#);
    let out = pump(&mut env, &mut host, 30.0, "log.includes('ended')", "log.join(',') + '|' + a.currentTime.toFixed(2) + '|' + ms.sourceBuffers.length + ',' + ms.activeSourceBuffers.length");
    assert!(out.starts_with("'closed,sourceopen:open:NaN,updatestart,update,updateend"), "{out}");
    assert!(out.contains("loadedmetadata:Infinity") || out.contains("loadedmetadata:1"), "{out}");
    assert!(out.contains("buffered:1:1.00"), "{out}");
    assert!(out.contains("ended:1.00"), "{out}");
    assert!(out.ends_with("ended|1.00|1,1'"), "{out}");
}

/// The player asks again after a connection that broke: the failed request
/// in between gave no samples, so it must not silence those allowed by CORS.
#[test]
fn element_audio_survives_a_failed_request_of_an_allowed_resource() {
    use rabbithole_net::{BrokeredResponse, BrokeredSocket, FetchError, Fetcher, Initiator, NetworkBroker, RedirectCheck, Request, Response, ResponseType, Url};
    use std::io::Read;
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> { Err(std::io::ErrorKind::ConnectionReset.into()) }
    }
    struct Flaky(std::sync::Arc<AtomicUsize>);
    impl NetworkBroker for Flaky {
        fn run(&self, req: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            if n == 1 { return Err(FetchError::Io("reset".into())); }
            let bytes = rabbithole_media::wav::encode(8000, 1, &vec![0.5; 64_000]);
            let length = bytes.len() as u64;
            let body: Box<dyn Read + Send> = if n == 0 { Box::new(std::io::Cursor::new(bytes[..8000].to_vec()).chain(Broken)) } else { Box::new(std::io::Cursor::new(bytes)) };
            Ok(BrokeredResponse {
                peer: None,
                url: req.url.clone(), status: 200, reason: None,
                headers: vec![("content-type".into(), "audio/wav".into())],
                content_length: Some(length), kind: ResponseType::Cors, url_list: vec![req.url.clone()],
                opaque: false, raw_head: None, body, abort: None,
            })
        }
        fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("no file") }
        fn websocket_connect(&self, _: &Url, _: &[String], _: &Initiator) -> Result<BrokeredSocket, String> { panic!("no socket") }
    }
    if !rabbithole_net::cors_enforced() { return; }
    null_audio();
    let requests = std::sync::Arc::new(AtomicUsize::new(0));
    let (mut env, mut host) = setup("<button>Play</button><audio crossorigin></audio>");
    let mut fetcher = Fetcher::isolated();
    fetcher.network_broker = Some(std::sync::Arc::new(Flaky(requests.clone())));
    env.net = Some(fetcher);
    let button = env.doc.find_element("button").unwrap();
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, r#"
        window.track = document.querySelector('audio');
        window.ctx = new AudioContext();
        ctx.createMediaElementSource(track).connect(ctx.destination);
        track.src = 'https://media.test/flaky.wav';
        track.play();
    "#);
    let out = pump(&mut env, &mut host, 20.0, "track.currentTime > 1 || track.error", "track.currentTime > 1 && !track.error");
    assert_eq!(out, "true");
    assert!(requests.load(Ordering::SeqCst) > 2);
    assert!(host.state.borrow().media_audible());
}

#[test]
fn element_audio_only_reaches_the_device_along_a_running_graph() {
    null_audio();
    let (mut env, mut host) = setup("<button>Play</button><audio></audio>");
    let button = env.doc.find_element("button").unwrap();
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, WAV_JS);
    let result = run(&mut env, &mut host, r#"
        window.track = document.querySelector('audio');
        window.ctx = new AudioContext();
        ctx.resume();
        window.input = ctx.createMediaElementSource(track);
        console.log(input.mediaElement === track, input.numberOfInputs, input.numberOfOutputs);
        try { new MediaElementAudioSourceNode(ctx, {mediaElement: track}); }
        catch (e) { console.log(e.name); }
        window.level = ctx.createGain();
        level.gain.value = 0.5;
        window.meter = ctx.createAnalyser();
        meter.fftSize = 1024;
        input.connect(level).connect(meter);
        window.signal = () => {
          const samples = new Float32Array(meter.fftSize);
          meter.getFloatTimeDomainData(samples);
          return samples.some(v => Math.abs(v) > 0.09) && samples.every(v => Math.abs(v) < 0.13);
        };
        track.src = URL.createObjectURL(new Blob([wav(8, 8000)], {type:'audio/wav'}));
        track.play();
    "#);
    assert_eq!(result, ["true 0 1", "InvalidStateError"]);
    let samples = pump(&mut env, &mut host, 15.0, "track.currentTime > .05 && signal()", "signal()");
    assert_eq!(samples, "true", "the analyser sees the gain-adjusted signal before the destination is wired");
    assert!(!host.state.borrow().media_audible());
    let frequency = run(&mut env, &mut host, r#"
        const bins = new Uint8Array(meter.frequencyBinCount);
        meter.getByteFrequencyData(bins);
        console.log(bins.some(v => v > 0));
        meter.connect(ctx.destination);
    "#);
    assert_eq!(frequency, ["true"]);
    assert!(host.state.borrow().media_audible());
    for operation in ["ctx.suspend()", "level.gain.value = 0", "track.muted = true", "input.disconnect()"] {
        run(&mut env, &mut host, operation);
        assert!(!host.state.borrow().media_audible(), "{operation}");
        assert_eq!(host.eval_for_console(&mut env, "signal()"), "false", "{operation}");
        run(&mut env, &mut host, "ctx.resume(); level.gain.value = .5; track.muted = false; input.connect(level);");
        assert!(host.state.borrow().media_audible());
    }
    run(&mut env, &mut host, "ctx.close()");
    assert!(!host.state.borrow().media_audible());
}

/// The broker delivers real, non-silent samples even for a normal, playable
/// cross-origin response. Only the explicit CORS request gets permission.
#[test]
fn element_audio_foreign_video_is_silent_from_the_start_and_rechecks_src() {
    use rabbithole_net::{
        BrokeredResponse, BrokeredSocket, FetchError, Fetcher, Initiator, NetworkBroker,
        RedirectCheck, Request, RequestMode, Response, ResponseType, Url,
    };
    struct MediaBroker;
    impl NetworkBroker for MediaBroker {
        fn run(&self, req: &Request, _: bool, _: Option<&RedirectCheck>) -> Result<BrokeredResponse, FetchError> {
            let body = rabbithole_media::wav::encode(8000, 1, &vec![0.5; 64_000]);
            let cors = req.mode == Some(RequestMode::Cors) && req.url.path != "/requested-only.wav";
            let mut headers = vec![("content-type".into(), "audio/wav".into())];
            if cors { headers.push(("access-control-allow-origin".into(), "https://example.test".into())); }
            let mut url_list = vec![req.url.clone()];
            // Even a final same-origin response can have a foreign hop.
            if req.url.path == "/redirect.wav" {
                url_list.push(Url::parse("https://media.test/hop").unwrap());
                url_list.push(req.url.clone());
            }
            // The browser can retain the taint of an earlier hop even
            // when only the final address is available to the renderer.
            let opaque = req.url.path == "/opaque.wav";
            if opaque { url_list.clear(); }
            Ok(BrokeredResponse {
                peer: None,
                url: req.url.clone(), status: 200, reason: None, headers,
                content_length: Some(body.len() as u64),
                kind: if cors { ResponseType::Cors } else { ResponseType::Basic },
                url_list, opaque, raw_head: None, body: Box::new(std::io::Cursor::new(body)), abort: None,
            })
        }
        fn read_file(&self, _: &Url) -> Result<Response, FetchError> { panic!("no file") }
        fn websocket_connect(&self, _: &Url, _: &[String], _: &Initiator) -> Result<BrokeredSocket, String> { panic!("no socket") }
    }

    null_audio();
    let (mut env, mut host) = setup("<button>Play</button><video></video>");
    let mut fetcher = Fetcher::isolated();
    fetcher.network_broker = Some(std::sync::Arc::new(MediaBroker));
    env.net = Some(fetcher);
    let button = env.doc.find_element("button").unwrap();
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, r#"
        window.video = document.querySelector('video');
        window.ctx = new AudioContext();
        ctx.resume();
        window.meter = ctx.createAnalyser();
        meter.fftSize = 32768;
        window.input = new MediaElementAudioSourceNode(ctx, {mediaElement: video});
        input.connect(meter).connect(ctx.destination);
        window.silent = () => {
          const samples = new Float32Array(meter.fftSize);
          samples.fill(1);
          meter.getFloatTimeDomainData(samples);
          return samples.every(s => s === 0);
        };
    "#);
    for (url, cors, audible) in [
        ("https://media.test/no-permission.wav", false, false),
        ("https://example.test/direct.wav", false, true),
        ("https://example.test/redirect.wav", false, false),
        ("https://example.test/opaque.wav", false, false),
        ("https://media.test/requested-only.wav", true, false),
        ("https://media.test/allowed.wav", true, rabbithole_net::cors_enforced()),
    ] {
        let attr = if cors { "video.setAttribute('crossorigin', 'anonymous')" } else { "video.removeAttribute('crossorigin')" };
        run(&mut env, &mut host, &format!("video.pause(); {attr}; video.src = '{url}'; video.play();"));
        let playing = format!("video.currentSrc === '{url}' && video.currentTime > .06 && !video.error");
        let advanced = pump(&mut env, &mut host, 15.0, &format!("({playing}) || video.error"), &playing);
        assert_eq!(advanced, "true", "the track actually played for {url}");
        assert_eq!(host.eval_for_console(&mut env, "silent()"), if audible { "false" } else { "true" }, "{url}");
        assert_eq!(host.state.borrow().media_audible(), audible, "{url}");
    }
}

#[test]
fn web_audio_decode_play_and_offline_render() {
    null_audio();
    let (mut env, mut host) = setup("<html><body></body></html>");
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        window.log = [];
        const ctx = new AudioContext();
        log.push(ctx.state, ctx.sampleRate);
        ctx.resume();
        ctx.decodeAudioData(wav(0.3, 8000)).then((b) => {{
          log.push('decoded:' + b.numberOfChannels + ':' + b.sampleRate + ':' + b.length + ':' + (b.getChannelData(0).some((x) => Math.abs(x) > 0.1)));
          const src = ctx.createBufferSource();
          const gain = ctx.createGain();
          gain.gain.value = 0.5;
          src.buffer = b;
          src.connect(gain).connect(ctx.destination);
          src.onended = () => log.push('ended');
          src.start();
        }}, (e) => log.push('decode error ' + e));
        ctx.decodeAudioData(new ArrayBuffer(10)).catch((e) => log.push('bad:' + e.name));
        const off = new OfflineAudioContext(1, 100, 8000);
        const osc = off.createOscillator();
        osc.frequency.value = 1000;
        osc.connect(off.destination);
        osc.start();
        off.startRendering().then((b) => log.push('offline:' + b.length + ':' + b.getChannelData(0)[2].toFixed(3)));
        "#
    ));
    let out = pump(&mut env, &mut host, 30.0, "log.includes('ended')", "log.join(',')");
    assert!(out.starts_with("'suspended,48000"), "{out}");
    assert!(out.contains("decoded:1:48000:14400:true"), "{out}");
    assert!(out.contains("bad:EncodingError"), "{out}");
    assert!(out.contains("offline:100:1.000"), "{out}");
    assert!(out.contains("ended"), "{out}");
}

/// Effect nodes that pages build into their graphs (three.js audio, game
/// engines) exist and pass audio through, so the graph still renders.
#[test]
fn web_audio_effect_nodes_connect_and_render() {
    null_audio();
    let (mut env, mut host) = setup("<html><body></body></html>");
    run(&mut env, &mut host, r#"
        window.log = [];
        const off = new OfflineAudioContext(2, 100, 8000);
        const osc = off.createOscillator();
        osc.frequency.value = 1000;
        const nodes = [off.createDynamicsCompressor(), off.createBiquadFilter(), off.createDelay(1), off.createStereoPanner(), off.createWaveShaper(), off.createAnalyser()];
        log.push(nodes.every((n) => n instanceof AudioNode), nodes[0].threshold.value, nodes[1].type, nodes[5].fftSize);
        const split = off.createChannelSplitter(2), merge = off.createChannelMerger(2);
        log.push(split.numberOfOutputs, merge.numberOfInputs, typeof off.createConvolver().buffer);
        let last = osc;
        for (const n of nodes) last = last.connect(n);
        last.connect(off.destination);
        osc.start();
        off.startRendering().then((b) => log.push('offline:' + b.length + ':' + b.getChannelData(0)[2].toFixed(3)));
    "#);
    let out = pump(&mut env, &mut host, 30.0, "log.some((e) => String(e).startsWith('offline'))", "log.join(',')");
    assert_eq!(out.trim_matches('\''), "true,-24,lowpass,2048,2,2,object,offline:100:1.000", "{out}");
}

/// `<source>` selection skips a resource whose only track cannot be decoded
/// (H.264 where it is unavailable) and plays the next playable source.
#[cfg(not(windows))]
#[test]
fn video_falls_back_from_undecodable_source() {
    null_audio();
    let bytes = |b: &[u8]| b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");
    let h264 = bytes(include_bytes!("../../media/tests/fixtures/green-h264-frag.mp4"));
    let vp9 = bytes(include_bytes!("../../media/tests/fixtures/blue-vp9.webm"));
    let (mut env, mut host) = setup("<html><body></body></html>");
    run(&mut env, &mut host, &format!(
        r#"
        const url = (a, type) => 'data:' + type + ';base64,' + btoa(String.fromCharCode(...a));
        window.log = [];
        const v = document.createElement('video');
        v.muted = true;
        const s1 = document.createElement('source');
        s1.src = url([{h264}], 'video/mp4'); s1.type = 'video/mp4';
        s1.addEventListener('error', () => log.push('source-error'));
        const s2 = document.createElement('source');
        s2.src = url([{vp9}], 'video/webm'); s2.type = 'video/webm';
        v.append(s1, s2);
        v.addEventListener('loadedmetadata', () => log.push('meta:' + v.currentSrc.slice(0, 15)));
        v.addEventListener('error', () => log.push('error'));
        document.body.append(v);
        window.v = v;
        "#
    ));
    let out = pump(&mut env, &mut host, 30.0, "log.some(e => e.startsWith('meta') || e === 'error')", "log.join(',') + '|' + v.canPlayType('video/mp4; codecs=\"avc1.42E01E\"') + '|' + v.canPlayType('video/webm; codecs=\"vp9\"')");
    if rabbithole_media::video::can_decode_video("h264") {
        // With a decoder the first (H.264) source plays; VP9 is still
        // reported as playable.
        assert_eq!(out.trim_matches('\''), "meta:data:video/mp4;|probably|probably", "{out}");
    } else {
        assert_eq!(out.trim_matches('\''), "source-error,meta:data:video/webm||probably", "{out}");
    }
}

/// Runs a `<video>` over typed data: sources `(fixture bytes, mime, type)`;
/// returns the log and the final `currentSrc` prefix.
fn video_with_sources(sources: &[(&[u8], &str, &str)], extra: &str) -> String {
    null_audio();
    let bytes = |b: &[u8]| b.iter().map(|x| x.to_string()).collect::<Vec<_>>().join(",");
    let (mut env, mut host) = setup("<html><body></body></html>");
    let mut js = String::from(
        "const url = (a, type) => 'data:' + type + ';base64,' + btoa(String.fromCharCode(...a));\nwindow.log = [];\nconst v = document.createElement('video');\nv.muted = true;\n",
    );
    for (i, (data, mime, ty)) in sources.iter().enumerate() {
        js += &format!("const s{i} = document.createElement('source'); s{i}.src = url([{}], '{mime}'); s{i}.type = '{ty}'; v.append(s{i});\n", bytes(data));
    }
    js += "v.addEventListener('loadedmetadata', () => log.push('meta:' + v.currentSrc.slice(0, 15)));\nv.addEventListener('error', () => log.push('error'));\ndocument.body.append(v);\nwindow.v = v;\n";
    run(&mut env, &mut host, &js);
    pump(&mut env, &mut host, 30.0, "log.some(e => e.startsWith('meta') || e === 'error')", &format!("log.join(',') + '|' + {extra}"))
}

/// A page whose only source is a typed VP9 WebM plays on every platform.
#[test]
fn video_plays_vp9_only_source() {
    let vp9 = include_bytes!("../../media/tests/fixtures/blue-vp9.webm");
    let out = video_with_sources(&[(vp9, "video/webm", "video/webm; codecs=\"vp9\"")], "v.canPlayType('video/webm; codecs=\"vp9\"')");
    assert_eq!(out.trim_matches('\''), "meta:data:video/webm|probably", "{out}");
}

/// VP9 first, H.264 second: the H.264 source is preferred where it decodes,
/// otherwise the VP9 one plays (and the H.264 one is never tried).
#[test]
fn video_prefers_later_h264_source_over_vp9() {
    let vp9 = include_bytes!("../../media/tests/fixtures/blue-vp9.webm");
    let h264 = include_bytes!("../../media/tests/fixtures/green-h264-frag.mp4");
    let out = video_with_sources(&[(vp9, "video/webm", "video/webm; codecs=\"vp9\""), (h264, "video/mp4", "video/mp4; codecs=\"avc1.42E01E\"")], "v.currentSrc.slice(0, 15)");
    let expected = if rabbithole_media::video::can_decode_video("h264") { "meta:data:video/mp4;|data:video/mp4;" } else { "meta:data:video/webm|data:video/webm" };
    assert_eq!(out.trim_matches('\''), expected, "{out}");
}

#[test]
fn inserting_siblings_before_selection_rejects_an_unsupported_source_once() {
    null_audio();
    let (mut env, mut host) = setup("<html><body></body></html>");
    run(&mut env, &mut host, &format!(r#"{WAV_JS}
        const el = document.createElement('video');
        el.muted = true;
        window.errors = 0;
        window.loaded = false;
        const bad = document.createElement('source');
        bad.src = 'data:video/unknown,unsupported';
        bad.type = 'video/unknown';
        bad.addEventListener('error', () => errors++);
        const next = document.createElement('source');
        next.src = URL.createObjectURL(new Blob([wav(0.1, 8000)], {{ type: 'audio/wav' }}));
        el.addEventListener('loadedmetadata', () => {{ loaded = true; }});
        el.appendChild(bad);
        el.appendChild(next);
        document.body.append(el);
    "#));
    let out = pump(&mut env, &mut host, 10.0, "loaded && errors", "[loaded,errors].join('|')");
    assert_eq!(out.trim_matches('\''), "true|1", "{out}");
}

#[test]
fn video_keeps_earlier_webm_when_preferred_mp4_fails_to_open() {
    let vp9 = include_bytes!("../../media/tests/fixtures/blue-vp9.webm");
    let out = video_with_sources(&[
        (vp9, "video/webm", "video/webm; codecs=\"vp9\""),
        (b"unavailable", "video/mp4", "video/mp4; codecs=\"avc1.42E01E\""),
    ], "v.currentSrc.slice(0, 15)");
    assert_eq!(out.trim_matches('\''), "meta:data:video/webm|data:video/webm", "{out}");
}

/// The MSE preference (hide VP9 where H.264 decodes) does not leak into
/// `canPlayType`.
#[test]
fn can_play_type_is_not_filtered_by_mse_preference() {
    null_audio();
    let (mut env, mut host) = setup("<html><body><video id=v></video></body></html>");
    let out = pump(&mut env, &mut host, 1.0, "true", "[document.getElementById('v').canPlayType('video/webm; codecs=\"vp9\"'), MediaSource.isTypeSupported('video/webm; codecs=\"vp9\"')].join('|')");
    let mse = if std::env::var("RH_VIDEO_CODECS").as_deref() == Ok("all") || !rabbithole_media::video::can_decode_video("h264") { "true" } else { "false" };
    assert_eq!(out.trim_matches('\''), format!("probably|{mse}"), "{out}");
}

/// A media element that stays out of the document releases its player (and
/// with it any platform decoder); a short move does not, and putting it
/// back loads it again.
#[test]
fn detached_media_element_releases_its_player() {
    null_audio();
    let (mut env, mut host) = setup("<html><body></body></html>");
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        const url = URL.createObjectURL(new Blob([wav(30, 8000)], {{ type: 'audio/wav' }}));
        window.a = document.createElement('audio');
        a.muted = true;
        a.src = url;
        document.body.appendChild(a);
        window.b = document.createElement('audio');
        b.muted = true;
        b.src = url;
        document.body.appendChild(b);
        "#
    ));
    pump(&mut env, &mut host, 5.0, "a.readyState >= 1 && b.readyState >= 1", "0");
    assert_eq!(host.state.borrow().media_player_count(), 2);
    // Moved within one task: keeps its player; detached for 10 s: released.
    run(&mut env, &mut host, "const p = a.parentNode; p.removeChild(a); p.appendChild(a); document.body.removeChild(b);");
    pump(&mut env, &mut host, 11.0, "false", "0");
    assert_eq!(host.state.borrow().media_player_count(), 1);
    // Put back: loads again.
    run(&mut env, &mut host, "document.body.appendChild(b);");
    pump(&mut env, &mut host, 5.0, "b.readyState >= 1", "0");
    assert_eq!(host.state.borrow().media_player_count(), 2);
    run(&mut env, &mut host, "a.remove(); b.remove();");
    pump(&mut env, &mut host, 11.0, "false", "0");
    assert_eq!(host.state.borrow().media_player_count(), 0);
}

/// A paused MSE video that was never played still hands its first picture
/// to the page when the decoder delivers it after the element reached
/// HAVE_ENOUGH_DATA and the stream ended (the poll must not stop before).
#[test]
fn paused_mse_video_hands_over_its_first_picture_after_the_poll_would_idle() {
    null_audio();
    for (fixture, mime, codec) in [
        ("blue-h264-bframes-frag.mp4", "video/mp4; codecs=\"avc1.64000a\"", "h264"),
        ("red-av1-frag.mp4", "video/mp4; codecs=\"av01.0.00M.08\"", "av1"),
    ] {
        if !rabbithole_media::video::can_decode_video(codec) {
            continue;
        }
        let data = std::fs::read(format!("{}/tests/fixtures/{fixture}", concat!(env!("CARGO_MANIFEST_DIR"), "/../media"))).unwrap();
        let (mut env, mut host) = setup("<html><body><video id=v muted playsinline></video></body></html>");
        if host.eval_for_console(&mut env, &format!("MediaSource.isTypeSupported('{mime}')")) != "true" {
            continue;
        }
        let buf = crate::fetch::make_array_buffer(host.realm(), data);
        host.realm().define_global("DATA", buf);
        run(&mut env, &mut host, &format!(r#"
            const v = document.getElementById('v');
            const ms = new MediaSource();
            ms.addEventListener('sourceopen', () => {{
              const sb = ms.addSourceBuffer('{mime}');
              sb.addEventListener('updateend', () => {{ if (ms.readyState === 'open') ms.endOfStream(); }});
              sb.appendBuffer(new Uint8Array(DATA));
            }});
            v.src = URL.createObjectURL(ms);
        "#));
        // Let the page's timers run without waiting for the decoder: the
        // element reaches HAVE_ENOUGH_DATA and the stream ends at once.
        let mut now = env.now.max(1000.0);
        let start = Instant::now();
        let mut settled = 0;
        while settled < 400 && start.elapsed().as_secs() < 10 {
            now += 30.0;
            env.now = now;
            host.run_timers(&mut env, now);
            host.run_jobs(&mut env);
            if host.eval_for_console(&mut env, "ms.readyState === 'ended' && v.readyState === 4") == "true" { settled += 1; }
        }
        // Then real time passes while the decoder works.
        let begin = Instant::now();
        while env.video_images == 0 && begin.elapsed().as_secs() < 20 {
            std::thread::sleep(Duration::from_millis(5));
            now += 5.0;
            env.now = now;
            host.run_timers(&mut env, now);
            host.run_jobs(&mut env);
        }
        assert!(env.video_images > 0, "{fixture}: the paused video's first picture never reached the page");
    }
}

const BLOCKED_VIDEO_PAGE: &str = "<html><body><video id=v autoplay muted loop></video><button id=b>Go</button></body></html>";

fn blocked_video_setup() -> (MockEnv, ScriptHost) {
    null_audio();
    crate::set_autoplay_allowed(false);
    let (mut env, mut host) = setup(BLOCKED_VIDEO_PAGE);
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        window.log = [];
        const v = document.getElementById('v');
        window.v = v;
        for (const e of ['play', 'playing', 'pause']) v.addEventListener(e, () => log.push(e));
        v.src = URL.createObjectURL(new Blob([wav(3, 8000)], {{ type: 'audio/wav' }}));
        "#
    ));
    (env, host)
}

#[test]
fn video_without_a_tap_stays_paused_and_loads_nothing() {
    let (mut env, mut host) = blocked_video_setup();
    // `autoplay` is ignored: nothing is fetched or decoded.
    let out = pump(&mut env, &mut host, 0.6, "false", "[v.paused, v.networkState, v.readyState, log.join('+')].join('|')");
    assert_eq!(out.trim_matches('\''), "true|1|0|", "{out}");
    run(&mut env, &mut host, "v.play().then(() => log.push('resolved'), (e) => log.push('rejected:' + e.name));");
    let out = pump(&mut env, &mut host, 5.0, "log.some(e => e.startsWith('rejected'))", "[v.paused, v.networkState, v.readyState, log.join('+')].join('|')");
    assert_eq!(out.trim_matches('\''), "true|1|0|rejected:NotAllowedError", "{out}");
    let errors = env.errors();
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn blocked_video_that_does_not_ask_to_autoplay_still_reports_load_and_error() {
    // Pages (and conformance tests) append a plain `<video src>` and wait for
    // its load or error event; only a video that asks to autoplay is held.
    null_audio();
    crate::set_autoplay_allowed(false);
    let (mut env, mut host) = setup("<html><body></body></html>");
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        window.log = [];
        const bad = document.createElement('video');
        bad.addEventListener('error', () => log.push('error:' + bad.error.code));
        bad.src = 'data:video/mp4;base64,' + btoa('not media at all'.repeat(40));
        document.body.appendChild(bad);
        const ok = document.createElement('video');
        ok.addEventListener('loadedmetadata', () => log.push('loadedmetadata'));
        ok.src = 'data:audio/wav;base64,' + btoa(String.fromCharCode(...new Uint8Array(wav(1, 8000))));
        document.body.appendChild(ok);
        window.ok = ok;
        "#
    ));
    let out = pump(&mut env, &mut host, 30.0, "log.includes('loadedmetadata') && log.some(e => e.startsWith('error'))", "log.join(',') + '|' + ok.paused");
    assert!(out.contains("error:4"), "{out}");
    assert!(out.contains("loadedmetadata"), "{out}");
    assert!(out.ends_with("|true'"), "{out}");
}

#[test]
fn video_play_from_the_pages_button_works_inside_the_taps_activation() {
    let (mut env, mut host) = blocked_video_setup();
    let button = env.doc.find_element("button").unwrap();
    // A trusted tap grants transient activation; the page's handler plays.
    run(&mut env, &mut host, "document.getElementById('b').addEventListener('mousedown', () => v.play().then(() => log.push('resolved'), (e) => log.push('rejected:' + e.name)));");
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    let out = pump(&mut env, &mut host, 30.0, "log.includes('resolved') || log.some(e => e.startsWith('rejected'))", "[v.paused, log.filter(e => e === 'play' || e === 'resolved' || e.startsWith('rejected')).join('+')].join('|')");
    assert_eq!(out.trim_matches('\''), "false|play+resolved", "{out}");
}

#[test]
fn tapping_an_autoplay_video_starts_it() {
    let (mut env, mut host) = blocked_video_setup();
    let video = env.doc.find_element("video").unwrap();
    let _ = pump(&mut env, &mut host, 0.3, "false", "1");
    host.dispatch_event(&mut env, video, "click", crate::EventInit::simple(true, true));
    let out = pump(&mut env, &mut host, 30.0, "!v.paused && v.readyState >= 3", "[v.paused, log.includes('play'), log.includes('playing')].join('|')");
    assert_eq!(out.trim_matches('\''), "false|true|true", "{out}");
}

#[test]
fn hidden_tab_parks_a_muted_video_and_resumes_it_with_the_page_still_playing() {
    null_audio();
    if !rabbithole_media::video::can_decode_video("h264") {
        return;
    }
    let data = include_bytes!("../../media/tests/fixtures/green-h264-frag.mp4").to_vec();
    let (mut env, mut host) = setup("<html><body><video id=v autoplay muted loop></video></body></html>");
    let buf = crate::fetch::make_array_buffer(host.realm(), data);
    host.realm().define_global("MP4", buf);
    run(&mut env, &mut host, r#"
        window.log = [];
        const v = document.getElementById('v');
        window.v = v;
        for (const e of ['pause', 'play', 'emptied']) v.addEventListener(e, () => log.push(e));
        v.src = URL.createObjectURL(new Blob([MP4], { type: 'video/mp4' }));
    "#);
    let _ = pump(&mut env, &mut host, 30.0, "!v.paused && v.readyState >= 3", "1");
    assert_eq!(pump(&mut env, &mut host, 0.0, "true", "String(v.paused)").trim_matches('\''), "false");
    run(&mut env, &mut host, "log.length = 0;");
    crate::set_page_hidden(true);
    // The poll parks it after half a second out of sight.
    let _ = pump(&mut env, &mut host, 2.0, "false", "1");
    let t1 = pump(&mut env, &mut host, 0.0, "true", "String(v.currentTime)");
    let _ = pump(&mut env, &mut host, 0.8, "false", "1");
    let t2 = pump(&mut env, &mut host, 0.0, "true", "String(v.currentTime)");
    assert_eq!(t1, t2, "a parked video's clock stands still");
    // The page sees nothing: still playing, no pause or play events.
    assert_eq!(pump(&mut env, &mut host, 0.0, "true", "[v.paused, log.join('+')].join('|')").trim_matches('\''), "false|");
    crate::set_page_hidden(false);
    let out = pump(&mut env, &mut host, 5.0, &format!("String(v.currentTime) !== '{}'", t1.trim_matches('\'')), "[v.paused, log.join('+')].join('|')");
    assert_eq!(out.trim_matches('\''), "false|", "{out}");
    crate::set_page_hidden(false);
}

fn click_at(env: &mut MockEnv, host: &mut ScriptHost, node: rabbithole_dom::NodeId, x: f32, y: f32) -> crate::DispatchResult {
    use crate::{EventDetail, EventInit};
    host.dispatch_event(env, node, "click", EventInit { bubbles: true, cancelable: true, detail: Some(EventDetail::Mouse { x, y, button: 0, buttons: 0, ctrl: false, shift: false, alt: false, meta: false }) })
}

/// A blocked autoplay video inside a link, the click-through structure of a
/// real news page: link > div (clickable) > div (click-through) > video
/// (click-through), plus a div the page may put over it. The page logs the
/// clicks the link receives. The engine's play button (a 48 px target at the
/// middle of a 400x300 box) is `button` in the mock environment.
fn linked_video_setup() -> (MockEnv, ScriptHost) {
    null_audio();
    crate::set_autoplay_allowed(false);
    let (mut env, mut host) = setup("<html><body><a id=l href='http://example.test/next'><div id=hit><div style='pointer-events:none'><video id=v autoplay muted loop style='pointer-events:none'></video></div></div></a><div id=over></div></body></html>");
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        window.log = [];
        const v = document.getElementById('v');
        window.v = v;
        document.getElementById('l').addEventListener('click', () => log.push('link-click'));
        v.src = URL.createObjectURL(new Blob([wav(3, 8000)], {{ type: 'audio/wav' }}));
        "#
    ));
    let video = env.doc.find_element("video").unwrap();
    env.button_hits = vec![(video, rabbithole_gfx::Rect::new(176.0, 126.0, 48.0, 48.0))];
    let _ = pump(&mut env, &mut host, 0.3, "false", "1");
    (env, host)
}

#[test]
fn tapping_the_play_button_of_a_click_through_linked_video_plays_it_and_does_not_follow_the_link() {
    let (mut env, mut host) = linked_video_setup();
    // The tap hits the clickable div (the video is click-through), not the video.
    let hit = env.doc.find_element("div").unwrap();
    let r = click_at(&mut env, &mut host, hit, 200.0, 150.0);
    assert!(r.default_prevented && r.default_action == crate::DefaultAction::None, "{:?}", r.default_action);
    let out = pump(&mut env, &mut host, 30.0, "!v.paused && v.readyState >= 3", "[v.paused, log.join('+')].join('|')");
    // The page never saw the click.
    assert_eq!(out.trim_matches('\''), "false|", "{out}");
}

#[test]
fn tapping_elsewhere_on_a_linked_blocked_video_follows_the_link() {
    let (mut env, mut host) = linked_video_setup();
    let hit = env.doc.find_element("div").unwrap();
    let r = click_at(&mut env, &mut host, hit, 20.0, 20.0);
    assert!(matches!(r.default_action, crate::DefaultAction::Navigate(_)), "{:?}", r.default_action);
    let out = pump(&mut env, &mut host, 0.5, "false", "[v.paused, log.join('+')].join('|')");
    assert_eq!(out.trim_matches('\''), "true|link-click", "{out}");
}

#[test]
fn a_button_the_engine_says_is_covered_gives_the_tap_to_the_page() {
    // The engine reports no visible button at the point (a page button, a
    // dialog or any content paints there): the click goes on to the link.
    let (mut env, mut host) = linked_video_setup();
    env.button_hits.clear();
    let hit = env.doc.find_element("div").unwrap();
    let r = click_at(&mut env, &mut host, hit, 200.0, 150.0);
    assert!(matches!(r.default_action, crate::DefaultAction::Navigate(_)), "{:?}", r.default_action);
    let out = pump(&mut env, &mut host, 0.5, "false", "[v.paused, log.join('+')].join('|')");
    assert_eq!(out.trim_matches('\''), "true|link-click", "{out}");
}

#[test]
fn a_page_button_over_the_video_gets_the_click_and_may_start_the_video() {
    let (mut env, mut host) = linked_video_setup();
    env.button_hits.clear(); // the page's button paints over ours
    run(&mut env, &mut host, "document.getElementById('over').addEventListener('click', () => { log.push('page-button'); v.play().catch(() => {}); });");
    let over = env.doc.find_element("div").unwrap();
    let over = env.doc.element_by_id("over").unwrap_or(over);
    // (The click on the page's own button is a trusted tap: transient activation.)
    host.dispatch_event(&mut env, over, "mousedown", crate::EventInit::simple(true, true));
    let _ = click_at(&mut env, &mut host, over, 200.0, 150.0);
    let out = pump(&mut env, &mut host, 30.0, "!v.paused", "[v.paused, log.join('+')].join('|')");
    assert_eq!(out.trim_matches('\''), "false|page-button", "{out}");
}

/// A video the page paused after a tap had started it: it gets the button
/// back, however long the page takes to be painted, and not under something.
#[test]
fn a_video_left_paused_waits_for_the_paint_to_know_if_its_button_is_seen() {
    for covered in [false, true] {
        let (mut env, mut host) = blocked_video_setup();
        let video = env.doc.find_element("video").unwrap();
        env.rects.insert(video, rabbithole_gfx::Rect::new(0.0, 0.0, 400.0, 300.0));
        let _ = pump(&mut env, &mut host, 0.3, "false", "1");
        host.dispatch_event(&mut env, video, "click", crate::EventInit::simple(true, true));
        let _ = pump(&mut env, &mut host, 30.0, "!v.paused && v.readyState >= 3", "1");
        // (Long after the press.)
        let _ = pump(&mut env, &mut host, 0.6, "false", "1");
        env.buttons_not_drawn = true;
        run(&mut env, &mut host, "v.pause();");
        let _ = pump(&mut env, &mut host, 2.0, "false", "1");
        let waits = |env: &MockEnv| env.doc.media_ui.get(&video).is_some_and(|u| u.blocked);
        assert!(waits(&env), "nothing is known before it is painted");
        env.buttons_not_drawn = false;
        if !covered { env.button_hits = vec![(video, rabbithole_gfx::Rect::new(176.0, 126.0, 48.0, 48.0))]; }
        let _ = pump(&mut env, &mut host, 1.0, "false", "1");
        assert_eq!(waits(&env), !covered);
        assert_eq!(pump(&mut env, &mut host, 0.0, "true", "String(v.paused)").trim_matches('\''), "true");
    }
}

#[test]
fn script_load_fetches_a_preload_none_video() {
    // Pages call `load()` and wait for `canplay` before they play; only the
    // automatic load of `preload=none` stays suspended.
    null_audio();
    let (mut env, mut host) = setup("<html><body><video id=v preload=none muted></video></body></html>");
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        window.log = [];
        const v = document.getElementById('v');
        window.v = v;
        v.addEventListener('canplay', () => log.push('canplay'));
        v.src = URL.createObjectURL(new Blob([wav(1, 8000)], {{ type: 'audio/wav' }}));
        "#
    ));
    let out = pump(&mut env, &mut host, 0.5, "false", "[v.networkState, v.readyState, log.join('+')].join('|')");
    assert_eq!(out.trim_matches('\''), "1|0|", "{out}");
    run(&mut env, &mut host, "v.load();");
    let out = pump(&mut env, &mut host, 10.0, "log.includes('canplay')", "log.join('+')");
    assert_eq!(out.trim_matches('\''), "canplay", "{out}");
}

/// Audible media keeps a hidden document at its normal timer rate; muted media does not.
#[test]
fn only_audible_media_exempts_a_hidden_document_from_throttling() {
    null_audio();
    let (mut env, mut host) = setup("<html><body><button id=b>Go</button></body></html>");
    // Unmuted audio starts only once the user has interacted with the page (as in `autoplay_policy_seek_and_errors`).
    let button = env.doc.find_element("button").unwrap();
    host.dispatch_event(&mut env, button, "mousedown", crate::EventInit::simple(true, true));
    run(&mut env, &mut host, &format!(
        r#"{WAV_JS}
        const a = new Audio();
        a.src = URL.createObjectURL(new Blob([wav(30, 8000)], {{ type: 'audio/wav' }}));
        window.a = a;
        a.play().catch(() => {{}});
        "#
    ));
    let _ = pump(&mut env, &mut host, 30.0, "a.readyState >= 3 && !a.paused", "1");
    host.document_ready(&mut env);
    host.set_throttled(true);
    host.set_hidden(true, env.now);
    // pump() advanced the clock; finish loading state for the check.
    assert!(host.media_active() && host.media_audible());
    assert!(!host.throttling(), "a playing, unmuted audio track exempts the hidden document");
    run(&mut env, &mut host, "a.muted = true;");
    let _ = pump(&mut env, &mut host, 1.0, "false", "1");
    assert!(host.throttling(), "muted media does not exempt it");
    run(&mut env, &mut host, "a.muted = false;");
    let _ = pump(&mut env, &mut host, 1.0, "false", "1");
    assert!(!host.throttling());
    run(&mut env, &mut host, "a.pause();");
    let _ = pump(&mut env, &mut host, 1.0, "false", "1");
    assert!(host.throttling(), "paused media does not exempt it");
    assert!(host.media_active() && !host.media_audible(), "a paused player is live but silent");
}

/// A realm without a fetcher has no network restrictions to inherit, so it
/// gets no media and no WebRTC interface instead of an unrestricted one.
#[test]
fn a_realm_without_a_fetcher_reaches_nothing() {
    null_audio();
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let url = format!("http://{}/a.wav", server.local_addr().unwrap());
    let (mut env, mut host) = setup("<html><body></body></html>");
    env.no_media_fetcher = true;
    run(&mut env, &mut host, &format!(
        r#"window.a = new Audio(); a.src = '{url}'; a.load();
        window.sdp = null;
        const pc = new RTCPeerConnection();
        pc.createDataChannel('x');
        pc.onicegatheringstatechange = () => {{ if (pc.iceGatheringState === 'complete') sdp = pc.localDescription.sdp; }};
        pc.createOffer().then(o => pc.setLocalDescription(o));
        "#
    ));
    let out = pump(&mut env, &mut host, 10.0, "a.error && sdp", "[!!a.error, sdp.includes('typ host')].join()");
    assert_eq!(out.trim_matches('\''), "true,false");
    assert_eq!(server.accept().map(|_| ()).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
}

#[test]
fn page_media_and_webrtc_obey_the_network_policy() {
    null_audio();
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    server.set_nonblocking(true).unwrap();
    let service = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    service.set_nonblocking(true).unwrap();
    let (mut env, mut host) = setup("<html><body></body></html>");
    let policy = rabbithole_net::AccessPolicy::new(false, false, Vec::new());
    env.net = Some(rabbithole_net::Fetcher::default().with_context(rabbithole_net::NetContext::restricted(policy)));
    run(&mut env, &mut host, &format!(
        r#"window.a = new Audio(); a.src = 'http://{}/a.wav'; a.load();
        window.open = false; window.added = false;
        const pc = new RTCPeerConnection(), other = new RTCPeerConnection();
        pc.onicecandidate = e => e.candidate && other.addIceCandidate(e.candidate);
        other.onicecandidate = e => e.candidate && pc.addIceCandidate(e.candidate);
        pc.createDataChannel('x').onopen = () => open = true;
        pc.createOffer().then(async o => {{
          await pc.setLocalDescription(o);
          await other.setRemoteDescription(o);
          const answer = await other.createAnswer();
          await other.setLocalDescription(answer);
          await pc.setRemoteDescription(answer);
          await pc.addIceCandidate({{candidate: 'candidate:1 1 udp 2122260223 127.0.0.1 {} typ host', sdpMLineIndex: 0}});
          added = true;
        }});
        "#,
        server.local_addr().unwrap(),
        service.local_addr().unwrap().port(),
    ));
    // Peers of the page still connect to each other.
    let out = pump(&mut env, &mut host, 20.0, "open && added && a.error", "[open, added, !!a.error].join()");
    assert_eq!(out.trim_matches('\''), "true,true,true");
    pump(&mut env, &mut host, 1.0, "false", "0");
    assert_eq!(server.accept().map(|_| ()).unwrap_err().kind(), std::io::ErrorKind::WouldBlock);
    assert!(service.recv_from(&mut [0; 2048]).is_err(), "a datagram reached a local service");
}
