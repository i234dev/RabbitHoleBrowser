use super::*;
use crate::demux::webm::build as wb;
use crate::mse::SourceBufferState;

fn null_env() {
    std::env::set_var("RH_AUDIO", "null");
}

fn wait_for(p: &Player, secs: f64, what: &str, f: impl Fn(&Status) -> bool) -> Status {
    let t0 = Instant::now();
    loop {
        let st = p.status();
        if f(&st) {
            return st;
        }
        if t0.elapsed().as_secs_f64() > secs {
            panic!("timed out waiting for {what}: {st:?}");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn wav_file_plays_seeks_and_ends() {
    null_env();
    let wav = crate::wav::encode(22_050, 2, &crate::wav::tone(22_050, 2, 440.0, 1.0, 0.5));
    let p = Player::new(PlayerSource::Bytes { data: wav, mime: "audio/wav".into() });
    let st = wait_for(&p, 30.0, "metadata", |s| s.ready >= 1);
    assert!((st.duration - 1.0).abs() < 0.01, "{st:?}");
    assert!(st.has_audio && !st.has_video);
    assert_eq!(st.audio_codec, "pcm");
    wait_for(&p, 30.0, "enough data", |s| s.ready == 4);
    p.play();
    wait_for(&p, 30.0, "time to advance", |s| s.time > 0.2);
    // Seek forward; time jumps and keeps going to the end.
    p.seek(0.7);
    let st = wait_for(&p, 30.0, "seek", |s| !s.seeking);
    assert!(st.time >= 0.69, "{st:?}");
    let st = wait_for(&p, 30.0, "end", |s| s.ended);
    assert!((st.time - 1.0).abs() < 0.02, "{st:?}");
    assert!(p.frames_played() > 0);
}

#[test]
fn pause_freezes_time_and_rate_speeds_up() {
    null_env();
    let wav = crate::wav::encode(48_000, 1, &crate::wav::tone(48_000, 1, 220.0, 3.0, 0.3));
    let p = Player::new(PlayerSource::Bytes { data: wav, mime: "audio/wav".into() });
    wait_for(&p, 30.0, "data", |s| s.ready == 4);
    p.set_rate(2.0);
    p.play();
    wait_for(&p, 30.0, "time to advance", |s| s.time > 0.5);
    p.pause();
    std::thread::sleep(Duration::from_millis(50));
    let t = p.status().time;
    // Double speed: media time = 2 x the output frames the mixer produced
    // (48 kHz source and null device), whatever the machine load.
    let expect = 2.0 * p.frames_played() as f64 / 48_000.0;
    assert!((t - expect).abs() < 0.05, "time {t} vs 2 x mixed {expect}");
    std::thread::sleep(Duration::from_millis(150));
    assert!((p.status().time - t).abs() < 1e-9);
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn fragmented_video_without_header_duration_uses_packet_end() {
    null_env();
    if !crate::video::can_decode_video("h264") {
        return;
    }
    let data = include_bytes!("../../tests/fixtures/green-h264-frag.mp4").to_vec();
    let p = Player::new(PlayerSource::Bytes { data, mime: "video/mp4".into() });
    let st = wait_for(&p, 10.0, "fragment duration", |s| s.duration.is_finite() || s.error.is_some());
    assert!(st.error.is_none() && st.has_video && !st.has_audio, "{st:?}");
    assert!((st.duration - 0.5).abs() < 0.001, "{st:?}");
    assert_eq!(st.seekable, vec![(0.0, st.duration)]);
    p.play();
    let st = wait_for(&p, 10.0, "fragment playback", |s| s.ended || s.error.is_some());
    assert!(st.error.is_none() && (st.time - 0.5).abs() < 0.001, "{st:?}");
}

#[test]
fn fragmented_audio_uses_packet_end_instead_of_zero_duration() {
    null_env();
    let data = include_bytes!("../../tests/fixtures/tone-frag.m4a").to_vec();
    let p = Player::new(PlayerSource::Bytes { data, mime: "audio/mp4".into() });
    let st = wait_for(&p, 10.0, "fragment duration", |s| s.duration.is_finite() || s.error.is_some());
    assert!(st.error.is_none() && st.has_audio && st.duration > 0.1, "{st:?}");
    assert_eq!(st.seekable, vec![(0.0, st.duration)]);
}

#[test]
fn unsupported_bytes_report_error() {
    null_env();
    let p = Player::new(PlayerSource::Bytes { data: b"this is not media at all, just text".repeat(20), mime: "text/plain".into() });
    let st = wait_for(&p, 30.0, "error", |s| s.error.is_some());
    assert_eq!(st.error.unwrap().0, ERR_SRC_NOT_SUPPORTED);
}

/// A video-only file whose codec this build cannot decode is unsupported
/// (as in browsers without that codec), not a silent picture-less play.
#[cfg(not(any(windows, target_os = "macos")))]
#[test]
fn undecodable_video_only_file_is_unsupported() {
    null_env();
    let data = std::fs::read(format!("{}/tests/fixtures/green-h264-frag.mp4", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let p = Player::new(PlayerSource::Bytes { data, mime: "video/mp4".into() });
    let st = wait_for(&p, 30.0, "error", |s| s.error.is_some() || s.ready >= 1);
    let (code, msg) = st.error.clone().unwrap_or_else(|| panic!("played an undecodable file: {st:?}"));
    assert_eq!(code, ERR_SRC_NOT_SUPPORTED);
    assert!(msg.contains("h264"), "{msg}");
}

#[test]
fn mse_opus_plays_buffered_range() {
    null_env();
    let h = MseHandle::new();
    let mut sb = SourceBufferState::new("audio/webm; codecs=\"opus\"").unwrap();
    sb.append(&wb::audio_init("A_OPUS", b"OpusHead\x01\x02\x38\x01\x80\xbb\0\0\0\0\0", 48000.0, 2, None)).unwrap();
    let toc = [(31u8 << 3) | 0b100];
    let blocks: Vec<(i16, &[u8])> = (0..50).map(|i| ((i * 20) as i16, &toc[..])).collect();
    sb.append(&wb::cluster(0, &blocks)).unwrap();
    {
        let mut m = h.lock();
        m.duration = 2.0;
        m.buffers.push(sb);
    }
    let p = Player::new(PlayerSource::Mse(h.clone()));
    // Generous timeouts and condition waits only: under heavy load the
    // pipeline is slower, never different.
    let st = wait_for(&p, 30.0, "ready", |s| s.ready >= 3);
    assert!(st.has_audio);
    assert_eq!(st.audio_codec, "opus");
    p.play();
    // Plays the first second, then stalls at the end of the buffered range
    // (readyState drops once the worker sees it).
    let st = wait_for(&p, 30.0, "stall at the buffered end", |s| s.time >= 0.98 && s.ready <= 2);
    assert!(st.time <= 1.0 + 1e-6, "{st:?}");
    // It stays there while no data arrives.
    std::thread::sleep(Duration::from_millis(200));
    let st = p.status();
    assert!(st.time <= 1.0 + 1e-6, "{st:?}");
    // Append the second second and end the stream: playback finishes.
    {
        let mut m = h.lock();
        m.buffers[0].append(&wb::cluster(1000, &blocks)).unwrap();
        m.ended = true;
    }
    let st = wait_for(&p, 30.0, "ended", |s| s.ended);
    assert!((st.time - 2.0).abs() < 0.05, "{st:?}");
    assert!(st.decoded_frames >= 96_000 - 312, "{st:?}");
}

#[test]
fn av1_key_frame_detection() {
    // Temporal delimiter + sequence header: a key frame.
    assert!(av1_is_key(&[0x12, 0x00, 0x0A, 0x01, 0x00]));
    // Temporal delimiter + frame OBU with frame_type INTER.
    assert!(!av1_is_key(&[0x12, 0x00, 0x32, 0x01, 0b0010_0000]));
    // Frame OBU with frame_type KEY.
    assert!(av1_is_key(&[0x32, 0x01, 0b0000_0000]));
}

#[test]
fn av1_decoder_opens() {
    let mut d = crate::video::Av1Decoder::new().expect("rav1d context");
    // Garbage in: no pictures, no crash.
    assert!(d.decode(&[0x12, 0x00, 0xff, 0xff], 0.0).is_empty());
    d.flush();
}

#[test]
fn mse_h264_configuration_change_rebuilds_the_decoder() {
    null_env();
    let read = |n: &str| std::fs::read(format!("{}/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let h = MseHandle::new();
    let mut sb = SourceBufferState::new("video/mp4; codecs=\"avc1.42c00a\"").unwrap();
    sb.append(&read("green-h264-frag.mp4")).unwrap();
    let end = sb.buffered().last().unwrap().1;
    sb.set_timestamp_offset(end);
    sb.append(&read("blue-h264-bframes-frag.mp4")).unwrap();
    // The second init segment changed the configuration: its frames carry a new generation.
    let cfgs: Vec<u32> = sb.tracks[0].frames.iter().map(|f| f.config).collect();
    assert_eq!(cfgs.first(), Some(&0), "{cfgs:?}");
    assert_eq!(cfgs.last(), Some(&1), "{cfgs:?}");
    {
        let mut m = h.lock();
        m.duration = sb.buffered().last().unwrap().1;
        m.ended = true;
        m.buffers.push(sb);
    }
    let p = Player::new(PlayerSource::Mse(h.clone()));
    if !crate::video::can_decode_video("h264") {
        // No decoder on this host: nothing to rebuild, nothing may panic.
        std::thread::sleep(Duration::from_millis(100));
        let _ = p.status();
        return;
    }
    p.play();
    let (mut serial, mut sizes) = (0, Vec::new());
    let t0 = Instant::now();
    while !sizes.contains(&(66, 42)) {
        assert!(t0.elapsed() < Duration::from_secs(30), "sizes {sizes:?} {:?}", p.status());
        if let Some((s, f)) = p.video_frame(serial) {
            serial = s;
            if !sizes.contains(&(f.width, f.height)) {
                sizes.push((f.width, f.height));
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    // (The first configuration's 64x48 frames may be presented too briefly
    // to sample; the 66x42 High-profile frames prove the rebuild.)
}

#[test]
fn every_decoded_picture_is_accounted_for() {
    null_env();
    if !crate::video::can_decode_video("h264") {
        return;
    }
    let read = |n: &str| std::fs::read(format!("{}/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let h = MseHandle::new();
    let mut sb = SourceBufferState::new("video/mp4; codecs=\"avc1.42c00a\"").unwrap();
    sb.append(&read("green-h264-frag.mp4")).unwrap();
    {
        let mut m = h.lock();
        m.duration = sb.buffered().last().unwrap().1;
        m.ended = true;
        m.buffers.push(sb);
    }
    let p = Player::new(PlayerSource::Mse(h.clone()));
    p.play();
    let t0 = Instant::now();
    let mut serial = 0;
    while p.video_stats().0 == 0 {
        assert!(t0.elapsed() < Duration::from_secs(30), "{:?}", p.status());
        if let Some((s, _)) = p.video_frame(serial) {
            serial = s;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let (shown, dropped) = p.video_stats();
    // Counters are process-wide (other tests add to them): the decoders
    // returned at least what this player shown and dropped.
    use crate::perf::{total, Counter};
    assert!(total(Counter::Decoded) >= shown + dropped, "decoded {} shown {shown} dropped {dropped}", total(Counter::Decoded));
    assert!(total(Counter::Shown) >= shown);
}

/// A page that cannot take the pictures (its copy path is slower than the
/// video) does not turn them into dropped frames: pictures put up for the
/// page count as shown whether or not the page read them, and only pictures
/// the player itself skipped as late are dropped.
#[test]
fn pictures_the_page_never_reads_are_not_dropped_frames() {
    null_env();
    if !crate::video::can_decode_video("h264") {
        return;
    }
    let read = |n: &str| std::fs::read(format!("{}/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let h = MseHandle::new();
    let mut sb = SourceBufferState::new("video/mp4; codecs=\"avc1.42c00a\"").unwrap();
    sb.append(&read("green-h264-frag.mp4")).unwrap();
    {
        let mut m = h.lock();
        m.duration = sb.buffered().last().unwrap().1;
        m.ended = true;
        m.buffers.push(sb);
    }
    let p = Player::new(PlayerSource::Mse(h.clone()));
    p.play();
    let t0 = Instant::now();
    // (Nothing reads `video_frame`.)
    while p.video_stats().0 < 3 {
        assert!(t0.elapsed() < Duration::from_secs(30), "{:?}", p.status());
        std::thread::sleep(Duration::from_millis(2));
    }
    let (shown, dropped) = p.video_stats();
    assert!(dropped < shown, "shown {shown} dropped {dropped}");
}
