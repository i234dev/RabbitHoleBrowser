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

fn sample_times(src: &RangedSource, id: u32) -> Option<VideoSampleTimes> {
    VideoTrack::read(src, id)?.times
}

/// Four one-byte samples. The media data precedes the movie metadata so
/// looking up composition times has to skip it without moving the demuxer.
fn progressive_mp4(version: u8, ctts: &[u32], stts: &[u32], edit: u32) -> RangedSource {
    progressive_mp4_with_sync(version, ctts, stts, edit, &[])
}

fn progressive_mp4_with_sync(version: u8, ctts: &[u32], stts: &[u32], edit: u32, sync: &[u32]) -> RangedSource {
    let entry = crate::demux::mp4::build::bx(b"avc1", &[0; 78]);
    let data = four_sample_mp4(version, ctts, stts, edit, sync, entry, &[0, 2, 1, 3]);
    RangedSource::from_bytes(data, "video/mp4")
}

fn four_sample_mp4(version: u8, ctts: &[u32], stts: &[u32], edit: u32, sync: &[u32], entry: Vec<u8>, data: &[u8]) -> Vec<u8> {
    use crate::demux::mp4::build::{bx, full};
    fn words(v: &[u32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_be_bytes()).collect()
    }
    let ftyp = bx(b"ftyp", b"isom\0\0\0\0isom");
    let mdat = bx(b"mdat", data);
    let stbl = bx(b"stbl", &[
        full(b"stsd", 0, 0, &[words(&[1]), entry].concat()),
        full(b"stts", 0, 0, &words(stts)),
        if ctts.is_empty() { Vec::new() } else { full(b"ctts", version, 0, &words(ctts)) },
        if sync.is_empty() { Vec::new() } else { full(b"stss", 0, 0, &words(sync)) },
        full(b"stsc", 0, 0, &words(&[1, 1, 4, 1])),
        full(b"stsz", 0, 0, &words(&[data.len() as u32 / 4, 4])),
        full(b"stco", 0, 0, &words(&[1, ftyp.len() as u32 + 8])),
    ].concat());
    let mdia = bx(b"mdia", &[
        full(b"mdhd", 0, 0, &words(&[0, 0, 1000, 160, 0])),
        full(b"hdlr", 0, 0, &[&[0; 4][..], b"vide", &[0; 13]].concat()),
        bx(b"minf", &stbl),
    ].concat());
    let tkhd = full(b"tkhd", 0, 3, &[words(&[0, 0, 7, 0, 160]), vec![0; 60]].concat());
    let edts = bx(b"edts", &full(b"elst", 0, 0, &words(&[1, 160, edit, 65536])));
    let trak = bx(b"trak", &[tkhd, edts, mdia].concat());
    let mvhd = full(b"mvhd", 0, 0, &[words(&[0, 0, 1000, 160]), vec![0; 80]].concat());
    let moov = bx(b"moov", &[mvhd, trak].concat());
    [ftyp, mdat, moov].concat()
}

#[test]
fn progressive_mp4_plays_av1_from_the_selected_sample_entry() {
    use crate::demux::mp4::build::bx;
    null_env();
    // Remux the first self-contained frame of the existing AV1 fixture.
    let mut sb = SourceBufferState::new("video/mp4; codecs=\"av01.0.00M.08\"").unwrap();
    sb.append(include_bytes!("../../tests/fixtures/red-av1-frag.mp4")).unwrap();
    let samples = sb.tracks[0].frames[0].data.repeat(4);
    let play = |kind, config: &[u8]| {
        let mut visual = vec![0; 78];
        visual[7] = 1;
        visual[24..28].copy_from_slice(&[0, 64, 0, 48]);
        visual.extend(bx(b"av1C", config));
        let data = four_sample_mp4(0, &[], &[1, 4, 40], 0, &[], bx(kind, &visual), &samples);
        Player::for_element(PlayerSource::Bytes { data, mime: "video/mp4".into() }, true)
    };

    let config = &[0x81, 0, 0x0c, 0];
    let p = play(b"av01", config);
    let st = wait_for(&p, 10.0, "paused AV1 picture", |s| s.error.is_some() || p.video_reader().current().is_some());
    assert!(st.error.is_none(), "{st:?}");
    assert_eq!((st.video_codec.as_str(), st.video_width, st.video_height), ("av1", 64, 48));
    let (_, frame) = p.video_reader().current().unwrap();
    assert_eq!((frame.width, frame.height), (64, 48));
    assert!(frame.rgba[0] > 200 && frame.rgba[1] < 40 && frame.rgba[2] < 40);

    // Bytes in the payload, a protected entry or a truncated record must
    // never select this decoder on their own.
    for bad in [play(b"dumm", config), play(b"encv", config), play(b"av01", &[0x81]), play(b"av01", &[0, 0, 0, 0])] {
        let st = wait_for(&bad, 10.0, "unsupported entry", |s| s.error.is_some() || s.ready > 0);
        assert_eq!(st.error.as_ref().map(|e| e.0), Some(ERR_SRC_NOT_SUPPORTED), "{st:?}");
    }
}

#[test]
fn progressive_mp4_presents_b_frames_in_order_after_seek() {
    // v0 with an origin edit and v1 with signed offsets encode the same
    // display order. Check actual packets, including seek and rewind.
    for (version, edit, offsets) in [(0, 80, [80, 120, 40, 80]), (1, 0, [0, 40, (-40i32) as u32, 0])] {
        let [a, b, c, d] = offsets;
        let src = progressive_mp4(version, &[4, 1, a, 1, b, 1, c, 1, d], &[1, 4, 40], edit);
        let mss = MediaSourceStream::new(Box::new(src.reader()), MediaSourceStreamOptions::default());
        let mut f = symphonia::default::get_probe().probe(&Hint::new(), mss, FormatOptions::default(), MetadataOptions::default()).unwrap();
        let track = &f.tracks()[0];
        let (id, tb) = (track.id, track.time_base);
        let times = sample_times(&src, id).unwrap();
        assert!(sample_times(&src, 1).is_none());
        for start in [0u32, 2, 0, 1] {
            f.seek(SeekMode::Accurate, SeekTo::Timestamp { ts: (start * 40).into(), track_id: id }).unwrap();
            for index in start..4 {
                let p = f.next_packet().unwrap().unwrap();
                let (pts, dts) = file_video_times(tb, Some(&times), p.pts.get());
                assert_eq!((pts * 1000.0).round(), p.data[0] as f64 * 40.0);
                assert_eq!((dts * 1000.0).round(), (index * 40) as f64 - edit as f64);
            }
        }
    }
}

#[test]
fn progressive_mp4_seeks_back_to_the_required_sync_sample() {
    // The third sample starts at tick 60, and is displayed at 70 when
    // using the composition offset. A seek to 65 must use the earlier key.
    for ctts in [&[1, 4, 10][..], &[]] {
        let src = progressive_mp4_with_sync(0, ctts, &[2, 2, 30, 2, 50], 0, &[2, 1, 3]);
        let mss = MediaSourceStream::new(Box::new(src.reader()), MediaSourceStreamOptions::default());
        let mut f = symphonia::default::get_probe().probe(&Hint::new(), mss, FormatOptions::default(), MetadataOptions::default()).unwrap();
        let (id, tb) = (f.tracks()[0].id, f.tracks()[0].time_base);
        let times = sample_times(&src, id).unwrap();
        for (ms, expected) in [(45, 0), (111, 60), (65, if ctts.is_empty() { 60 } else { 0 }), (70, 60), (0, 0)] {
            let time = Time::try_from_secs_f64(ms as f64 / 1000.0).unwrap();
            let position = file_seek_target(time, None, Some(id), tb, Some(&times));
            f.seek(SeekMode::Accurate, position).unwrap();
            let first = f.next_packet().unwrap().unwrap();
            assert_eq!(first.pts.get(), expected, "target {ms}, offsets {ctts:?}");
        }
    }
}

#[test]
fn the_last_movie_box_can_extend_to_the_end_of_the_resource() {
    use std::io::Read;
    let src = progressive_mp4_with_sync(0, &[1, 4, 40], &[1, 4, 40], 40, &[2, 1, 4]);
    let mut bytes = Vec::new();
    src.reader().read_to_end(&mut bytes).unwrap();
    let pos = bytes.windows(4).position(|k| k == b"moov").unwrap();
    bytes[pos - 4..pos].fill(0);
    let src = RangedSource::from_bytes(bytes, "video/mp4");
    let times = sample_times(&src, 7).unwrap();
    assert_eq!(times.sync_at_or_before(119), Some(0));
    assert_eq!(times.sync_at_or_before(120), Some(120));
    assert_eq!(times.timestamps(120), Some((120, 80)));
}

#[test]
fn a_bad_sync_table_cannot_break_composition_times() {
    for sync in [&[0][..], &[1, 0], &[2, 1], &[2, 3, 2], &[2, 1, 1], &[1, 5], &[u32::MAX, 1]] {
        let src = progressive_mp4_with_sync(0, &[1, 4, 40], &[1, 4, 40], 40, sync);
        let times = sample_times(&src, 7).unwrap();
        assert_eq!(times.sync_at_or_before(120), None);
        assert_eq!(times.timestamps(80), Some((80, 40)));
    }
}

#[test]
fn progressive_mp4_joins_variable_duration_runs_and_ignores_bad_tables() {
    let src = progressive_mp4(1, &[2, 3, 10, 1, 0], &[2, 2, 30, 2, 50], 0);
    let times = sample_times(&src, 7).unwrap();
    assert_eq!(times.timestamps(60), Some((70, 60)));
    assert_eq!(times.timestamps(110), Some((110, 110)));
    assert_eq!(times.timestamps(160), None);
    for ctts in [&[0][..], &[1, 0, 5], &[1, 3, 1], &[1, 5, 1], &[u32::MAX, 4, 0]] {
        assert!(sample_times(&progressive_mp4(0, ctts, &[1, 4, 40], 0), 7).is_none());
    }
    assert_eq!(file_video_times(TimeBase::try_new(1, 1000), None, 100), (0.1, 0.1));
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

fn paused_mse_video(fixture: &str, mime: &str, codec: &str) -> Option<Player> {
    if !crate::video::can_decode_video(codec) {
        return None;
    }
    let data = std::fs::read(format!("{}/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let h = MseHandle::new();
    let mut sb = SourceBufferState::new(mime).unwrap();
    sb.append(&data).unwrap();
    {
        let mut m = h.lock();
        m.duration = sb.buffered().last().unwrap().1;
        m.buffers.push(sb);
    }
    Some(Player::new(PlayerSource::Mse(h)))
}

/// An MSE video that was never played still shows its first picture, and a
/// seek while paused shows the picture at the new position.
#[test]
fn paused_mse_video_shows_first_picture_and_follows_seeks() {
    null_env();
    for (fixture, mime, codec) in [("red-av1-frag.mp4", "video/mp4; codecs=\"av01.0.00M.08\"", "av1"), ("blue-h264-bframes-frag.mp4", "video/mp4; codecs=\"avc1.64000a\"", "h264")] {
        let Some(p) = paused_mse_video(fixture, mime, codec) else { continue };
        let reader = p.video_reader();
        let t0 = Instant::now();
        while reader.current().is_none() {
            assert!(t0.elapsed() < Duration::from_secs(20), "{fixture}: no first picture while paused: {:?}", p.status());
            std::thread::sleep(Duration::from_millis(5));
        }
        let (first, _) = reader.current().unwrap();
        let d = p.status().duration;
        p.seek(d * 0.5);
        let t0 = Instant::now();
        loop {
            // The picture belongs to the new position's generation.
            if let Some((serial, _)) = reader.current() {
                if serial != first && !p.status().seeking {
                    break;
                }
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "{fixture}: no picture after a seek while paused: {:?}", p.status());
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

#[test]
fn seek_during_video_receive_preserves_the_new_key_frame() {
    // Change generation after run_video has read it but before it receives
    // a packet, without relying on thread scheduling or a platform decoder.
    struct DecoderOnSeek(Arc<Shared>, Arc<Mutex<Vec<f64>>>);

    impl crate::video::VideoDecoder for DecoderOnSeek {
        fn flush(&mut self) {
            self.0.seek_gen.store(1, Ordering::SeqCst);
        }
        fn decode(&mut self, _: &[u8], pts: f64) -> Vec<VideoFrame> {
            self.1.lock().unwrap().push(pts);
            Vec::new()
        }
    }

    null_env();
    for stale_first in [false, true] {
        let shared = Arc::new(Shared::new());
        let decoded = Arc::new(Mutex::new(Vec::new()));
        let decoder = Box::new(DecoderOnSeek(shared.clone(), decoded.clone()));
        let (tx, rx) = std::sync::mpsc::channel();
        let stale = (0, true, 5.0);
        let key = (1, true, 0.0);
        let first = if stale_first { [stale, key] } else { [key, stale] };
        for (gen, key, pts) in first.into_iter().chain([(1, false, 0.04)]) {
            tx.send(VideoInput::Packet(VPacket { pts, dts: pts, key, data: Arc::from([]), gen, config: 0, new_cfg: None })).unwrap();
        }
        drop(tx);
        run_video(&shared, rx, None, decoder, (String::new(), Vec::new()));
        assert_eq!(*decoded.lock().unwrap(), vec![0.0, 0.04]);
    }
}

#[test]
fn direct_seek_hides_preroll_until_target_or_end() {
    struct Frames;
    impl crate::video::VideoDecoder for Frames {
        fn flush(&mut self) {}
        fn decode(&mut self, _: &[u8], pts: f64) -> Vec<VideoFrame> {
            vec![VideoFrame { pts, width: 1, height: 1, rgba: Arc::new(vec![0; 4]), timing: None }]
        }
    }

    null_env();
    for (target, expected) in [(0.08, 0.08), (0.10, 0.08), (0.20, 0.12)] {
        let shared = Arc::new(Shared::new());
        shared.ctl().wall_time = target;
        shared.seek_gen.store(1, Ordering::SeqCst);
        let done = shared.clone();
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || done.stop.store(true, Ordering::SeqCst));
        shared.video.lock().unwrap().wake = Some(Arc::downgrade(&wake));
        let (tx, rx) = std::sync::mpsc::channel();
        // The first visible picture must be the one covering the target,
        // including a paused seek between frames or past the final frame.
        for pts in [0.0, 0.08, 0.12] {
            tx.send(VideoInput::Packet(VPacket { pts, dts: pts, key: true, data: Arc::from([]), gen: 1, config: 0, new_cfg: None })).unwrap();
        }
        tx.send(VideoInput::End(1)).unwrap();
        drop(tx);
        run_video(&shared, rx, None, Box::new(Frames), (String::new(), Vec::new()));
        assert_eq!(shared.video.lock().unwrap().last_pts, Some(expected), "seek to {target}");
    }
}

#[test]
fn a_packet_decoded_across_seek_cannot_advance_the_audio_clock() {
    null_env();
    let shared = Arc::new(Shared::new());
    let player = Player { shared: shared.clone(), picture_after: None };
    player.seek(5.0);
    let old = shared.seek_gen.load(Ordering::SeqCst);
    let pcm = Pcm { rate: 48000, channels: 1, samples: vec![0.0; 480] };
    player.seek(0.0);
    let mut pushed = false;
    push_file_pcm(&shared, old, 5.0, pcm.clone(), 5.0, &mut pushed);
    assert_eq!(shared.sink.queued_end(), 0.0);
    assert!(player.status().seeking);
    assert!(!pushed);
    let current = shared.seek_gen.load(Ordering::SeqCst);
    push_file_pcm(&shared, current, 0.0, pcm, 0.0, &mut pushed);
    assert_eq!(shared.sink.queued_end(), 0.01);
    assert!(!player.status().seeking);
    assert!(pushed);
}

#[test]
fn the_copy_path_skips_an_unread_picture_from_before_a_seek() {
    null_env();
    let shared = Arc::new(Shared::new());
    let player = Player { shared: shared.clone(), picture_after: None };
    {
        let mut v = shared.video.lock().unwrap();
        v.serial = 1;
        v.frame = Some(VideoFrame { pts: 4.0, width: 1, height: 1, rgba: Arc::new(vec![0; 4]), timing: None });
    }
    player.seek(0.0);
    assert!(player.video_reader().current().is_none());
    assert!(player.video_frame(0).is_none());
}

#[test]
fn the_old_end_of_playback_does_not_stop_a_new_seek() {
    null_env();
    let shared = Arc::new(Shared::new());
    let player = Player { shared: shared.clone(), picture_after: None };
    player.play();
    player.seek(1.0);
    // The old audio queue was drained just before the seek.
    end_playback(&shared, 5.0);
    assert!(!player.status().ended);
    assert!(shared.ctl().playing);
    assert_eq!(shared.ctl().wall_time, 1.0);
}

#[test]
fn an_old_file_read_cannot_signal_end_of_input_after_a_seek() {
    null_env();
    let shared = Arc::new(Shared::new());
    let player = Player { shared: shared.clone(), picture_after: None };
    let old = shared.seek_gen.load(Ordering::SeqCst);
    player.seek(0.0);
    finish_file_input(&shared, old, true);
    assert!(!shared.sink.drained());
    assert!(player.status().seeking);
    assert_eq!(player.status().seek_serial, 0);
    finish_file_input(&shared, shared.seek_gen.load(Ordering::SeqCst), true);
    assert!(shared.sink.drained());
    assert!(!player.status().seeking);
    assert_eq!(player.status().seek_serial, 1);
}

#[test]
fn silent_file_does_not_spend_its_duration_waiting_for_headers() {
    use crate::source::{ByteFetcher, FetchStream};
    struct Pending(Mutex<std::sync::mpsc::Receiver<()>>);
    impl ByteFetcher for Pending {
        fn open(&self, _: &str, _: u64) -> Result<FetchStream, String> {
            self.0.lock().unwrap().recv().map_err(|e| e.to_string())?;
            let data = include_bytes!("../../tests/fixtures/red-av1.webm");
            Ok(FetchStream {
                reader: Box::new(std::io::Cursor::new(data.as_slice())),
                total: Some(data.len() as u64),
                offset: 0,
                content_type: "video/webm".into(),
            })
        }
    }

    null_env();
    let (release, rx) = std::sync::mpsc::channel();
    let fetcher = Arc::new(Pending(Mutex::new(rx)));
    let p = Player::for_element(PlayerSource::Url { url: "https://example.test/clip.webm".into(), fetcher }, true);
    p.play();
    // Simulate time passing while the response is unavailable.
    p.shared.ctl().wall_at -= Duration::from_secs(2);
    let waited = p.status().time;
    p.pause();
    release.send(()).unwrap();
    assert_eq!(waited, 0.0);
    let st = wait_for(&p, 10.0, "paused picture after download", |s| s.error.is_some() || p.video_reader().current().is_some());
    assert!(st.has_video && !st.has_audio && st.error.is_none(), "{st:?}");
    assert_eq!(st.time, 0.0);
    assert_eq!(p.video_reader().current().unwrap().1.pts, 0.0);
    p.play();
    wait_for(&p, 10.0, "silent video clock", |s| s.time > 0.0);
}

#[test]
fn a_delayed_picture_cannot_start_the_clock_of_a_new_seek() {
    null_env();
    let shared = Arc::new(Shared::new());
    let p = Player { shared: shared.clone(), picture_after: None };
    shared.ctl().file_video = FileVideo::Ready;
    p.play();
    p.seek(3.0);
    let old = shared.seek_gen.load(Ordering::SeqCst);
    p.seek(1.0);
    shared.ctl().wall_at -= Duration::from_secs(2);
    shared.start_file_clock(old);
    end_playback(&shared, 2.0);
    assert_eq!(shared.time(), 1.0);
    assert!(shared.ctl().playing);
    assert!(!p.status().ended);

    p.pause();
    shared.start_file_clock(shared.seek_gen.load(Ordering::SeqCst));
    assert_eq!(shared.time(), 1.0);
    p.play();
    shared.ctl().wall_at -= Duration::from_secs(1);
    assert!(shared.time() >= 2.0);
}

#[test]
fn file_seek_waits_for_both_tracks_in_either_order() {
    null_env();
    for audio_first in [false, true] {
        let shared = Arc::new(Shared::new());
        let p = Player { shared: shared.clone(), picture_after: None };
        shared.ctl().file_video = FileVideo::Ready;
        shared.ctl().audio_clock = true;
        p.seek(3.0);
        shared.ctl().seek.take();
        let gen = shared.seek_gen.load(Ordering::SeqCst);
        let mut pushed = false;
        for audio in [audio_first, !audio_first] {
            if audio {
                let pcm = Pcm { rate: 48000, channels: 1, samples: vec![0.0; 480] };
                push_file_pcm(&shared, gen, 3.0, pcm, 3.0, &mut pushed);
            } else {
                shared.start_file_clock(gen);
            }
            assert_eq!(p.status().seeking, audio == audio_first);
        }
        assert_eq!(p.status().seek_serial, 1);
    }
}

#[test]
fn leading_audio_can_unblock_a_file_while_the_decoder_needs_more_packets() {
    struct NoPictures;
    impl crate::video::VideoDecoder for NoPictures {
        fn flush(&mut self) {}
        fn decode(&mut self, _: &[u8], _: f64) -> Vec<VideoFrame> { Vec::new() }
    }

    null_env();
    let shared = Arc::new(Shared::new());
    let p = Player { shared: shared.clone(), picture_after: None };
    shared.ctl().file_video = FileVideo::Waiting;
    shared.ctl().audio_clock = true;
    p.play();
    let pcm = Pcm { rate: 8000, channels: 1, samples: vec![0.0; 16000] };
    let mut pushed = false;
    push_file_pcm(&shared, 0, 0.0, pcm, 0.0, &mut pushed);
    assert!(pushed && shared.sink.buffered_secs() > AHEAD);

    let (tx, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        run_video(&shared, rx, None, Box::new(NoPictures), (String::new(), Vec::new()));
    });
    wait_for(&p, 10.0, "leading audio", |s| s.time > 0.0);
    drop(tx);
    worker.join().unwrap();
}

#[test]
fn buffered_av1_picture_is_presented_while_the_next_packet_is_decoding() {
    // The third packet makes the second picture due, then waits for it.
    // Presenting only on return from decode() would miss this deadline.
    struct Burst {
        shared: Arc<Shared>,
        presented: std::sync::mpsc::Receiver<()>,
        observed: Arc<AtomicBool>,
    }
    impl crate::video::VideoDecoder for Burst {
        fn flush(&mut self) {}
        fn decode(&mut self, _: &[u8], pts: f64) -> Vec<VideoFrame> {
            if pts == 20.0 {
                self.shared.ctl().wall_time = 10.0;
                let done = self.presented.recv_timeout(Duration::from_secs(5)).is_ok();
                self.observed.store(done, Ordering::SeqCst);
            }
            vec![VideoFrame { pts, width: 1, height: 1, rgba: Arc::new(vec![0; 4]), timing: None }]
        }
    }

    null_env();
    let shared = Arc::new(Shared::new());
    let p = Player { shared: shared.clone(), picture_after: None };
    shared.ctl().file_video = FileVideo::Waiting;
    let (shown, presented) = std::sync::mpsc::channel();
    let watch = shared.clone();
    let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        if watch.video.lock().unwrap().last_pts == Some(10.0) {
            let _ = shown.send(());
        }
    });
    p.video_reader().listen(&wake);
    let observed = Arc::new(AtomicBool::new(false));
    let decoder = Burst { shared: shared.clone(), presented, observed: observed.clone() };
    let (tx, rx) = std::sync::mpsc::channel();
    for pts in [0.0, 10.0, 20.0] {
        tx.send(VideoInput::Packet(VPacket { pts, dts: pts, key: true, data: Arc::from([]), gen: 0, config: 0, new_cfg: None })).unwrap();
    }
    drop(tx);
    p.play();
    run_video(&shared, rx, None, Box::new(decoder), ("av1".into(), Vec::new()));
    assert!(observed.load(Ordering::SeqCst));
}

#[test]
fn paused_seek_restores_readiness_even_if_the_file_reader_is_backpressured() {
    null_env();
    let shared = Arc::new(Shared::new());
    let p = Player { shared: shared.clone(), picture_after: None };
    shared.ctl().file_video = FileVideo::Ready;
    shared.status().has_video = true;
    let src = RangedSource::from_bytes(vec![0; 1024], "video/mp4");
    p.seek(2.26);
    shared.ctl().seek.take();
    let gen = shared.seek_gen.load(Ordering::SeqCst);
    finish_file_input(&shared, gen, false);
    update_file_status(&shared, &src, 11.25, false);
    assert!(p.status().seeking);
    assert_eq!(p.status().ready, 1);
    // The compressed packet channel fills before the decoder catches up.
    // Once paused on the target it will not request another packet.
    shared.start_file_clock(gen);
    let status = p.status();
    assert!(!status.seeking);
    assert_eq!(status.ready, 4);
}

#[test]
fn a_terminal_file_failure_prevents_restarting_the_sink() {
    null_env();
    let shared = Arc::new(Shared::new());
    let p = Player { shared: shared.clone(), picture_after: None };
    shared.ctl().file_video = FileVideo::Waiting;
    p.play();
    shared.fail(ERR_DECODE, "test failure".into());
    shared.start_file_clock(0);
    p.play();
    assert!(!shared.ctl().playing);
}

#[test]
fn queued_audio_does_not_finish_a_paused_video_seek_without_a_picture() {
    null_env();
    let shared = Arc::new(Shared::new());
    let p = Player { shared: shared.clone(), picture_after: None };
    shared.ctl().file_video = FileVideo::Ready;
    shared.ctl().audio_clock = true;
    p.seek(3.0);
    shared.ctl().seek.take();
    let gen = shared.seek_gen.load(Ordering::SeqCst);
    let mut pushed = false;
    let pcm = Pcm { rate: 8000, channels: 1, samples: vec![0.0; 16000] };
    push_file_pcm(&shared, gen, 3.0, pcm, 3.0, &mut pushed);
    assert!(pushed && shared.sink.buffered_secs() > AHEAD);
    shared.allow_leading_audio(gen);
    assert!(p.status().seeking);
    assert_eq!(p.time(), 3.0);
    shared.start_file_clock(gen);
    assert!(!p.status().seeking);
    assert_eq!(p.status().seek_serial, 1);
    assert_eq!(p.frames_played(), 0);
}

#[test]
fn paused_audio_read_ahead_is_bounded_and_preserves_packet_order() {
    use symphonia::core::units::{Duration as PacketDuration, Timestamp};
    let packet = |id, size| Packet::new(id, Timestamp::ZERO, PacketDuration::ZERO, vec![0; size]);
    let mut held = PausedAudio::default();
    held.push(packet(1, 1024 * 1024));
    assert!(!held.can_buffer());
    assert_eq!(held.pop().unwrap().track_id, 1);
    for id in 0..1024 {
        assert!(held.can_buffer());
        held.push(packet(id, 1));
    }
    assert!(!held.can_buffer());
    for id in 0..1024 {
        assert_eq!(held.pop().unwrap().track_id, id);
    }
    assert!(held.pop().is_none());
    assert_eq!(held.bytes, 0);
}

/// The players of the tests below, at rest: name, player, its MediaSource.
fn players_at_rest() -> Vec<(&'static str, Player, Option<MseHandle>)> {
    let read = |n: &str| std::fs::read(format!("{}/tests/fixtures/{n}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let file = |n: &str, mime: &str| Player::for_element(PlayerSource::Bytes { data: read(n), mime: mime.into() }, mime.starts_with("video"));
    let mut players = vec![
        ("audio file", file("tone.webm", "audio/webm"), None),
        ("video file", file("red-av1.webm", "video/webm"), None),
    ];
    for (name, fixture, mime, codec) in [("media source", "red-av1-frag.mp4", "video/mp4; codecs=\"av01.0.00M.08\"", "av1"), ("media source with an h264 video", "blue-h264-bframes-frag.mp4", "video/mp4; codecs=\"avc1.64000a\"", "h264")] {
        if !crate::video::can_decode_video(codec) {
            continue;
        }
        let h = MseHandle::new();
        let mut sb = SourceBufferState::new(mime).unwrap();
        sb.append(&read(fixture)).unwrap();
        {
            let mut m = h.lock();
            m.duration = sb.buffered().last().unwrap().1;
            m.buffers.push(sb);
        }
        players.push((name, Player::new(PlayerSource::Mse(h.clone())), Some(h)));
    }
    for (name, p, _) in &players {
        wait_for(p, 30.0, name, |s| s.error.is_none() && s.ready >= 2 && (!s.has_video || p.video_reader().current().is_some()));
    }
    players
}

/// Wait until the threads of `p` sleep and stay asleep.
fn wait_for_rest(name: &str, p: &Player) {
    let t0 = Instant::now();
    loop {
        let before = p.shared.sleeps.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(250));
        if p.shared.sleeps.load(Ordering::SeqCst) == before {
            return;
        }
        assert!(t0.elapsed() < Duration::from_secs(30), "{name}: its threads never rest: {:?}", p.status());
    }
}

#[test]
fn a_paused_or_ended_player_sleeps_until_it_is_used() {
    null_env();
    for (name, p, mse) in players_at_rest() {
        wait_for_rest(name, &p);
        if let Some(h) = &mse {
            // The page ends the stream: a paused player sees it.
            h.lock().ended = true;
            wait_for(&p, 10.0, name, |s| s.idle);
            wait_for_rest(name, &p);
        }
        p.play();
        let end = wait_for(&p, 30.0, name, |s| s.ended);
        wait_for_rest(name, &p);
        // A media element plays again from the start.
        let serial = p.status().seek_serial;
        p.seek(0.0);
        wait_for(&p, 10.0, name, |s| !s.seeking && s.seek_serial > serial && s.ready >= 2);
        wait_for_rest(name, &p);
        p.play();
        let again = wait_for(&p, 30.0, name, |s| s.ended);
        assert!((again.time - end.time).abs() < 0.05, "{name}: {end:?} {again:?}");
        // Nothing holds on to a dropped player.
        let shared = Arc::downgrade(&p.shared);
        drop(p);
        let t0 = Instant::now();
        while shared.strong_count() != 0 {
            assert!(t0.elapsed() < Duration::from_secs(10), "{name}: a thread is left");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

/// Commands come at every moment of the threads' way to sleep.
#[test]
fn no_command_to_a_player_going_to_sleep_is_lost() {
    null_env();
    for (name, p, mse) in players_at_rest() {
        let length = p.status().duration;
        for round in 0..120u32 {
            std::thread::sleep(Duration::from_millis(u64::from(round * 7 % 60)));
            let serial = p.status().seek_serial;
            p.seek(length * f64::from(round % 5) / 10.0);
            wait_for(&p, 10.0, name, |s| !s.seeking && s.seek_serial > serial);
            match round % 3 {
                0 => {
                    p.play();
                    let from = p.status().time;
                    wait_for(&p, 10.0, name, |s| s.time > from || s.ended);
                    p.pause();
                }
                1 => {
                    if let Some(h) = &mse {
                        let ended = !p.status().idle;
                        h.lock().ended = ended;
                        wait_for(&p, 10.0, name, |s| s.idle == ended);
                    }
                }
                _ => {}
            }
        }
    }
}
