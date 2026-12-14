//! Decoding of small generated fixtures (0.5 s 440 Hz tones and a red
//! 64×48 AV1 clip, made with ffmpeg from synthetic sources: no
//! third-party content) through every container / codec path.

use rabbithole_media::demux::{ParseEvent, TrackKind};
use rabbithole_media::mse::SourceBufferState;
use rabbithole_media::oneshot::decode_all;
use rabbithole_media::player::{Player, PlayerSource};
use std::time::{Duration, Instant};

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

/// Dominant frequency estimate from zero crossings.
fn frequency(x: &[f32], rate: u32) -> f32 {
    let skip = x.len() / 10;
    let x = &x[skip..x.len() - skip];
    let crossings = x.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count();
    crossings as f32 * rate as f32 / x.len() as f32
}

#[test]
fn every_audio_format_decodes_to_the_tone() {
    for name in ["tone.mp3", "tone.ogg", "tone.opus", "tone.webm", "tone.flac", "tone.m4a", "tone-frag.m4a"] {
        let d = decode_all(fixture(name), 48_000).unwrap_or_else(|e| panic!("{name}: {e}"));
        let secs = d.channels[0].len() as f32 / d.rate as f32;
        assert!((0.4..0.65).contains(&secs), "{name}: {secs} s");
        let f = frequency(&d.channels[0], d.rate);
        assert!((f - 440.0).abs() < 15.0, "{name}: {f} Hz");
        let peak = d.channels[0].iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!(peak > 0.05, "{name}: peak {peak}");
    }
}

#[test]
fn files_play_through_the_player() {
    std::env::set_var("RH_AUDIO", "null");
    for (name, mime) in [("tone.mp3", "audio/mpeg"), ("tone.webm", "audio/webm"), ("tone.m4a", "audio/mp4"), ("tone.ogg", "audio/ogg")] {
        let p = Player::new(PlayerSource::Bytes { data: fixture(name), mime: mime.into() });
        let t0 = Instant::now();
        while p.status().ready < 4 {
            assert!(t0.elapsed() < Duration::from_secs(30), "{name}: {:?}", p.status());
            std::thread::sleep(Duration::from_millis(10));
        }
        let st = p.status();
        assert!((st.duration - 0.5).abs() < 0.1, "{name}: {st:?}");
        p.play();
        while !p.status().ended {
            assert!(t0.elapsed() < Duration::from_secs(30), "{name}: {:?}", p.status());
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(p.status().decoded_frames > 20_000, "{name}: {:?}", p.status());
    }
}

#[test]
fn mse_parses_real_webm_and_fragmented_mp4() {
    for (name, mime, codec) in [("tone.webm", "audio/webm; codecs=\"opus\"", "opus"), ("tone-frag.m4a", "audio/mp4; codecs=\"mp4a.40.2\"", "aac"), ("red-av1-frag.mp4", "video/mp4; codecs=\"av01.0.00M.08\"", "av1"), ("red-av1.webm", "video/webm; codecs=\"av01.0.00M.08\"", "av1")] {
        let mut sb = SourceBufferState::new(mime).unwrap();
        let bytes = fixture(name);
        // Append in odd-sized pieces.
        let mut inits = Vec::new();
        for c in bytes.chunks(333) {
            inits.extend(sb.append(c).unwrap_or_else(|e| panic!("{name}: {e}")).inits);
        }
        assert_eq!(inits.len(), 1, "{name}");
        assert_eq!(inits[0].0[0].codec, codec, "{name}");
        let b = sb.buffered();
        assert_eq!(b.len(), 1, "{name}: {b:?}");
        assert!(b[0].0 < 0.05 && (b[0].1 - 0.5).abs() < 0.1, "{name}: {b:?}");
        let kind = sb.tracks[0].info.kind;
        assert_eq!(kind, if codec == "av1" { TrackKind::Video } else { TrackKind::Audio });
        let _ = ParseEvent::Init { tracks: Vec::new(), duration: None };
    }
}

#[test]
fn av1_frames_decode_to_red() {
    let mut sb = SourceBufferState::new("video/webm").unwrap();
    sb.append(&fixture("red-av1.webm")).unwrap();
    let frames = &sb.tracks[0].frames;
    assert!(frames.len() >= 4, "{}", frames.len());
    let mut dec = rabbithole_media::video::Av1Decoder::new().unwrap();
    let mut pics = Vec::new();
    for f in frames {
        pics.extend(dec.decode(&f.data, f.pts));
    }
    assert!(!pics.is_empty());
    let p = &pics[0];
    assert_eq!((p.width, p.height), (64, 48));
    let (r, g, b) = (p.rgba[0], p.rgba[1], p.rgba[2]);
    assert!(r > 200 && g < 60 && b < 60, "pixel {r},{g},{b}");
}

#[test]
fn av1_file_shows_frames_in_the_player() {
    std::env::set_var("RH_AUDIO", "null");
    let p = Player::new(PlayerSource::Bytes { data: fixture("red-av1.webm"), mime: "video/webm".into() });
    let t0 = Instant::now();
    loop {
        if let Some((_, f)) = p.video_frame(0) {
            assert_eq!((f.width, f.height), (64, 48));
            assert!(f.rgba[0] > 200);
            break;
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "{:?}", p.status());
        std::thread::sleep(Duration::from_millis(10));
    }
    let st = p.status();
    assert!(st.has_video && st.video_codec == "av1", "{st:?}");
}

#[test]
fn vp9_frames_decode_to_blue_in_mse_and_files() {
    use rabbithole_media::video::{can_decode_video, is_key, new_decoder};
    assert!(can_decode_video("vp9"));
    let mut sb = SourceBufferState::new("video/webm; codecs=\"vp9\"").unwrap();
    sb.append(&fixture("blue-vp9.webm")).unwrap();
    assert_eq!(sb.tracks[0].info.codec, "vp9");
    let frames = &sb.tracks[0].frames;
    assert!(frames[0].key && is_key("vp9", &frames[0].data));
    assert!(!is_key("vp9", &frames[1].data));
    let mut dec = new_decoder("vp9", &[]).unwrap();
    let mut pics = Vec::new();
    for f in frames {
        pics.extend(dec.decode(&f.data, f.pts));
    }
    assert!(pics.len() >= 4, "{}", pics.len());
    let p = &pics[0];
    assert_eq!((p.width, p.height), (64, 48));
    let (r, g, b) = (p.rgba[0], p.rgba[1], p.rgba[2]);
    assert!(b > 200 && r < 60 && g < 60, "pixel {r},{g},{b}");
    // Through the player (direct file).
    std::env::set_var("RH_AUDIO", "null");
    let player = Player::new(PlayerSource::Bytes { data: fixture("blue-vp9.webm"), mime: "video/webm".into() });
    let t0 = Instant::now();
    while player.video_frame(0).is_none() {
        assert!(t0.elapsed() < Duration::from_secs(30), "{:?}", player.status());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn h264_bitstream_helpers() {
    use rabbithole_media::video::{avcc_parameter_sets, h264_is_key, h264_nals, h264_to_annexb};
    let mut sb = SourceBufferState::new("video/mp4; codecs=\"avc1.42c00a\"").unwrap();
    sb.append(&fixture("green-h264-frag.mp4")).unwrap();
    let t = &sb.tracks[0];
    assert_eq!(t.info.codec, "h264");
    let ps = avcc_parameter_sets(&t.info.codec_private);
    assert_eq!(ps.len(), 2);
    assert_eq!(ps[0][0] & 0x1f, 7); // SPS
    assert_eq!(ps[1][0] & 0x1f, 8); // PPS
    let first = &t.frames[0];
    assert!(first.key && h264_is_key(&first.data));
    assert!(!h264_is_key(&t.frames[1].data));
    let annexb = h264_to_annexb(&first.data, &ps);
    assert!(annexb.starts_with(&[0, 0, 0, 1]));
    let types: Vec<u8> = h264_nals(&annexb).map(|n| n[0] & 0x1f).collect();
    assert_eq!(&types[..2], &[7, 8]);
    assert!(types.contains(&5));
}

#[test]
fn h264_sps_dimensions_match_the_fixtures() {
    use rabbithole_media::video::{avcc_parameter_sets, h264_sps_dimensions};
    for (name, codec, size) in [("green-h264-frag.mp4", "avc1.42c00a", (64, 48)), ("blue-h264-bframes-frag.mp4", "avc1.64000a", (66, 42))] {
        let mut sb = SourceBufferState::new(&format!("video/mp4; codecs=\"{codec}\"")).unwrap();
        sb.append(&fixture(name)).unwrap();
        let ps = avcc_parameter_sets(&sb.tracks[0].info.codec_private);
        assert_eq!(h264_sps_dimensions(&ps[0]), Some(size), "{name}");
    }
    assert_eq!(h264_sps_dimensions(&[0x67, 0x42]), None);
    assert_eq!(h264_sps_dimensions(&[0x68, 0xcb, 0x83, 0xcb, 0x20]), None);
}

#[test]
fn progressive_file_plays_again_after_ending() {
    std::env::set_var("RH_AUDIO", "null");
    for name in ["tone.m4a", "tone-he.m4a"] {
        let p = Player::new(PlayerSource::Bytes { data: fixture(name), mime: "audio/mp4".into() });
        let t0 = Instant::now();
        for round in 0..3 {
            p.play();
            while !p.status().ended {
                assert!(t0.elapsed() < Duration::from_secs(30), "{name} round {round}: {:?}", p.status());
                assert!(p.status().error.is_none(), "{name} round {round}: {:?}", p.status());
                std::thread::sleep(Duration::from_millis(10));
            }
            // As a looping element does: back to the start, play again.
            p.seek(0.0);
            while p.status().ended || p.status().seeking {
                assert!(t0.elapsed() < Duration::from_secs(30), "{name} round {round} seek: {:?}", p.status());
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(p.status().error.is_none(), "{name} round {round}: {:?}", p.status());
        }
    }
}

/// Decode every H.264 frame of an fMP4 fixture through the platform
/// decoder (None when this host has none).
fn decode_h264_fixture(name: &str, mime: &str) -> Option<Vec<rabbithole_media::video::VideoFrame>> {
    if !rabbithole_media::video::can_decode_video("h264") {
        return None;
    }
    let mut sb = SourceBufferState::new(mime).unwrap();
    sb.append(&fixture(name)).unwrap();
    let t = &sb.tracks[0];
    let mut dec = rabbithole_media::video::new_decoder("h264", &t.info.codec_private).expect("h264 decoder");
    let mut out = Vec::new();
    for f in &t.frames {
        out.extend(dec.decode(&f.data, f.pts));
    }
    out.extend(dec.end_of_stream());
    Some(out)
}

/// Mean RGB of the picture.
fn mean_rgb(f: &rabbithole_media::video::VideoFrame) -> [f32; 3] {
    let mut s = [0f64; 3];
    for p in f.rgba.chunks_exact(4) {
        for c in 0..3 {
            s[c] += p[c] as f64;
        }
    }
    let n = (f.rgba.len() / 4) as f64;
    [(s[0] / n) as f32, (s[1] / n) as f32, (s[2] / n) as f32]
}

#[test]
fn h264_frames_decode_to_green() {
    let Some(frames) = decode_h264_fixture("green-h264-frag.mp4", "video/mp4; codecs=\"avc1.42c00a\"") else { return };
    assert!(!frames.is_empty());
    for f in &frames {
        assert_eq!((f.width, f.height), (64, 48));
        assert_eq!(f.rgba.len(), 64 * 48 * 4);
        let [r, g, b] = mean_rgb(f);
        assert!(g > r + 40.0 && g > b + 40.0, "not green: {r} {g} {b}");
    }
    assert!(frames.windows(2).all(|w| w[0].pts < w[1].pts));
}

#[test]
fn h264_bframes_come_out_in_presentation_order() {
    let Some(frames) = decode_h264_fixture("blue-h264-bframes-frag.mp4", "video/mp4; codecs=\"avc1.64000a\"") else { return };
    assert_eq!(frames.len(), 12);
    assert!(frames.windows(2).all(|w| w[0].pts < w[1].pts), "pts: {:?}", frames.iter().map(|f| f.pts).collect::<Vec<_>>());
    for f in &frames {
        assert_eq!((f.width, f.height), (66, 42));
        let [r, g, b] = mean_rgb(f);
        assert!(b > r + 40.0 && b > g + 40.0, "not blue: {r} {g} {b}");
    }
}

/// Per-frame decode + RGBA conversion time of a fragmented H.264 MP4 given
/// by `RH_H264_BENCH` (a manual measurement: `cargo test --release --
/// --ignored --nocapture h264_decode_speed`).
#[test]
#[ignore]
fn h264_decode_speed() {
    let Ok(path) = std::env::var("RH_H264_BENCH") else { return };
    if !rabbithole_media::video::can_decode_video("h264") {
        return;
    }
    let mut sb = SourceBufferState::new("video/mp4; codecs=\"avc1.4d401f\"").unwrap();
    sb.append(&std::fs::read(path).unwrap()).unwrap();
    let t = &sb.tracks[0];
    let mut dec = rabbithole_media::video::new_decoder("h264", &t.info.codec_private).expect("h264 decoder");
    let start = Instant::now();
    let mut n = 0;
    for f in &t.frames {
        n += dec.decode(&f.data, f.pts).len();
    }
    n += dec.end_of_stream().len();
    let el = start.elapsed();
    println!("h264 bench: {n} frames of {} in {:?}: {:.2} ms/frame", t.frames.len(), el, el.as_secs_f64() * 1000.0 / n.max(1) as f64);
}

/// HE-AAC (AAC-LC core + SBR, made with `afconvert -d aach`): Symphonia
/// accepts the stream and decodes the AAC-LC core without SBR (half the
/// sample rate, half the bandwidth); the tone survives.
#[test]
fn he_aac_decodes_to_the_tone() {
    let d = decode_all(fixture("tone-he.m4a"), 0).unwrap();
    let secs = d.channels[0].len() as f32 / d.rate as f32;
    assert!((0.4..0.7).contains(&secs), "{secs} s at {} Hz", d.rate);
    let f = frequency(&d.channels[0], d.rate);
    assert!((f - 440.0).abs() < 20.0, "{f} Hz at {} Hz", d.rate);
    println!("he-aac: {} Hz, {} channels, {secs} s, {f} Hz", d.rate, d.channels.len());
}

#[test]
fn segment_boundaries_preserve_codec_configuration_frames_and_timing() {
    // Serve the same synthetic clips in one piece, a byte at a time, and
    // chunks that split headers, configuration and media in different places.
    // Demuxing AVC here never invokes a video decoder.
    for (name, mime) in [
        ("blue-vp9.webm", "video/webm"), ("red-av1.webm", "video/webm"),
        ("red-av1-frag.mp4", "video/mp4"), ("blue-h264-bframes-frag.mp4", "video/mp4"),
        ("green-h264-frag.mp4", "video/mp4"), ("tone.webm", "audio/webm"),
        ("tone-frag.m4a", "audio/mp4"),
    ] {
        let bytes = fixture(name);
        let parse = |size| {
            let mut parser = rabbithole_media::demux::parser_for(mime).unwrap();
            let mut events = Vec::new();
            for chunk in bytes.chunks(size) {
                events.extend(parser.push(chunk).unwrap_or_else(|e| panic!("{name} in chunks of {size}: {e}")));
            }
            events
        };
        let expected = parse(bytes.len());
        assert!(expected.iter().any(|e| matches!(e, ParseEvent::Init { .. })));
        assert!(expected.iter().any(|e| matches!(e, ParseEvent::Frame(_))));
        for size in [1, 2, 3, 5, 7, 8, 13, 16, 29, 64, 127, 256, 511] {
            let actual = parse(size);
            assert_eq!(actual.len(), expected.len(), "{name} in chunks of {size}");
            for (a, b) in actual.iter().zip(&expected) {
                match (a, b) {
                    (ParseEvent::Init { tracks: x, duration: dx }, ParseEvent::Init { tracks: y, duration: dy }) => {
                        assert_eq!(dx, dy);
                        assert_eq!(x.len(), y.len());
                        for (x, y) in x.iter().zip(y) {
                            assert_eq!((x.id, x.kind, &x.codec, &x.codec_private), (y.id, y.kind, &y.codec, &y.codec_private));
                            assert_eq!((x.width, x.height, x.channels, x.sample_rate), (y.width, y.height, y.channels, y.sample_rate));
                            assert_eq!((x.default_duration, x.encrypted), (y.default_duration, y.encrypted));
                        }
                    }
                    (ParseEvent::Frame(x), ParseEvent::Frame(y)) => {
                        assert_eq!((x.track, x.config, x.key), (y.track, y.config, y.key));
                        assert_eq!((x.pts, x.dts, x.dur), (y.pts, y.dts, y.dur));
                        assert_eq!(x.data, y.data, "{name} in chunks of {size}");
                    }
                    _ => panic!("event order changed for {name} in chunks of {size}"),
                }
            }
        }
    }
}
