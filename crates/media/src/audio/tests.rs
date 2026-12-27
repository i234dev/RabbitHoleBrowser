use super::*;

fn null_env() {
    // Tests never touch a real device.
    std::env::set_var("RH_AUDIO", "null");
}

#[test]
fn stereo_conversion() {
    assert_eq!(to_stereo(&[0.5, -0.5], 1), vec![[0.5, 0.5], [-0.5, -0.5]]);
    assert_eq!(to_stereo(&[0.1, 0.2, 0.3, 0.4], 2), vec![[0.1, 0.2], [0.3, 0.4]]);
    let six = to_stereo(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0], 6);
    assert!(six[0][0] > 0.3 && six[0][1] == 0.0);
}

#[test]
fn linear_resample_lengths() {
    let f = vec![[0.0f32, 0.0]; 44100];
    assert_eq!(resample_linear(&f, 44100, 48000).len(), 48000);
    assert_eq!(resample_linear(&f, 44100, 22050).len(), 22050);
}

fn state() -> SinkState {
    SinkState {
        queue: VecDeque::new(),
        queue_start: 0.0,
        pos: 0.0,
        rate: 0,
        playing: true,
        volume: 1.0,
        muted: false,
        speed: 1.0,
        last_gain: 1.0,
        element: None,
        eos: false,
        clock: 0.0,
        floor: 0.0,
        underrun: false,
        frames_mixed: 0,
    }
}

#[test]
fn mixing_advances_clock_and_resamples() {
    let mut st = state();
    st.rate = 24_000;
    st.queue.extend(std::iter::repeat_n([0.5f32, 0.5], 24_000));
    let mut out = vec![[0.0f32; 2]; 4800];
    mix_sink(&mut st, &mut out, 48_000, 0.0);
    // 4800 output frames at 48 kHz = 0.1 s = 2400 source frames.
    assert!((st.clock - 0.1).abs() < 1e-3, "clock {}", st.clock);
    assert!(out.iter().all(|f| (f[0] - 0.5).abs() < 1e-3));
    assert!(!st.underrun);
    // Double speed consumes twice as fast.
    st.speed = 2.0;
    mix_sink(&mut st, &mut out, 48_000, 0.0);
    assert!((st.clock - 0.3).abs() < 1e-3, "clock {}", st.clock);
}

#[test]
fn mixing_underrun_and_volume() {
    let mut st = state();
    st.rate = 48_000;
    st.volume = 0.5;
    st.last_gain = 0.5;
    st.queue.extend(std::iter::repeat_n([1.0f32, 1.0], 100));
    let mut out = vec![[0.0f32; 2]; 480];
    mix_sink(&mut st, &mut out, 48_000, 0.0);
    assert!(st.underrun);
    assert!((out[10][0] - 0.5).abs() < 1e-6);
    assert_eq!(out[200][0], 0.0);
    // Muted: silence but time advances.
    let mut st = state();
    st.rate = 48_000;
    st.muted = true;
    st.last_gain = 0.0;
    st.queue.extend(std::iter::repeat_n([1.0f32, 1.0], 4800));
    let mut out = vec![[0.0f32; 2]; 480];
    mix_sink(&mut st, &mut out, 48_000, 0.0);
    assert!(out.iter().all(|f| f[0] == 0.0));
    assert!((st.clock - 0.01).abs() < 1e-6);
}

#[test]
fn push_aligns_timestamps() {
    null_env();
    let sink = AudioSink::new();
    sink.flush(10.0);
    // A chunk that starts before the seek target is trimmed.
    sink.push(9.5, 1000, 1, &vec![0.25; 1000]);
    assert!((sink.queued_end() - 10.5).abs() < 1e-6, "end {}", sink.queued_end());
    assert!((sink.buffered_secs() - 0.5).abs() < 1e-3);
    // A gap is filled with silence.
    sink.push(11.0, 1000, 1, &vec![0.25; 500]);
    assert!((sink.queued_end() - 11.5).abs() < 1e-6, "end {}", sink.queued_end());
    // Overlap is dropped.
    sink.push(11.25, 1000, 1, &vec![0.25; 500]);
    assert!((sink.queued_end() - 11.75).abs() < 1e-6, "end {}", sink.queued_end());
}

#[test]
fn null_sink_plays_in_real_time() {
    null_env();
    let sink = AudioSink::new();
    sink.flush(0.0);
    sink.push(0.0, 48_000, 2, &crate::wav::tone(48_000, 2, 440.0, 1.0, 0.5));
    sink.set_eos(true);
    sink.set_playing(true);
    let t0 = std::time::Instant::now();
    std::thread::sleep(Duration::from_millis(300));
    let c = sink.clock();
    let el = t0.elapsed().as_secs_f64();
    assert!(c > 0.1 && c <= el + 0.05, "clock {c} after {el}s");
    sink.set_playing(false);
    std::thread::sleep(Duration::from_millis(50));
    let paused = sink.clock();
    std::thread::sleep(Duration::from_millis(100));
    assert!((sink.clock() - paused).abs() < 1e-9, "clock moved while paused");
    let s = stats();
    assert_eq!(s.backend, "null");
    assert!(s.frames > 0 && s.nonsilent_samples > 0 && s.peak > 0.3, "{s:?}");
}

#[test]
fn backend_selection_by_name() {
    // Automatic selection considers every backend.
    for b in ["aaudio", "pulse", "alsa", "wasapi", "coreaudio"] {
        assert!(wants_backend("", b), "{b}");
    }
    assert!(wants_backend("aaudio", "aaudio") && wants_backend("android", "aaudio"));
    assert!(!wants_backend("aaudio", "pulse") && !wants_backend("aaudio", "alsa"));
    assert!(wants_backend("pulse", "pulse") && wants_backend("pipewire", "pulse"));
    assert!(!wants_backend("pulse", "aaudio") && !wants_backend("alsa", "aaudio"));
    assert!(wants_backend("alsa", "alsa") && !wants_backend("alsa", "pulse"));
}

#[test]
fn i16_conversion_rounds_and_clamps() {
    let mut out = vec![7i16; 3];
    f32_to_i16(&[0.0, 1.0, -1.0, 2.0, -3.0, 0.5, -0.5], &mut out);
    assert_eq!(out, vec![0, 32767, -32767, 32767, -32767, 16384, -16384]);
}

#[test]
fn output_is_listed_on_about_media() {
    null_env();
    let sink = AudioSink::new();
    sink.set_playing(true);
    std::thread::sleep(Duration::from_millis(100));
    let text = crate::perf::about_text();
    assert!(text.contains("audio output: "), "{text}");
    drop(sink);
}

/// With nothing to play the output closes, and it opens again at every moment
/// of closing. (The mixer is one for the process: other tests may play now.)
#[test]
fn the_output_closes_while_nothing_plays() {
    null_env();
    let sink = AudioSink::new();
    sink.flush(0.0);
    sink.push(0.0, 48_000, 2, &vec![0.25; 48_000 * 2 * 20]);
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let t0 = Instant::now();
        while !done() {
            assert!(t0.elapsed() < Duration::from_secs(60), "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let plays = || {
        let (frames, clock) = (sink.frames_mixed(), sink.clock());
        sink.set_playing(true);
        wait("the sink plays", &|| sink.frames_mixed() > frames && sink.clock() > clock);
        sink.set_playing(false);
    };
    plays();
    wait("the output closes", &|| !mixer().lock().running);
    let clock = sink.clock();
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(sink.clock(), clock, "the clock stands still");
    plays();
    for round in 0..20u64 {
        std::thread::sleep(OUTPUT_REST - Duration::from_millis(10) + Duration::from_millis(round));
        plays();
    }
}

fn element_input() -> SinkState {
    let mut st = state();
    st.rate = 48_000;
    st.queue.extend(std::iter::repeat_n([0.75, 0.25], 2048));
    st
}

#[test]
fn element_audio_no_direct_mix_and_the_clock_keeps_going() {
    let access = Arc::new(MediaReadAccess::default());
    access.response(true);
    let mut st = element_input();
    let mut direct = [[0.0; 2]; 32];
    mix_sink(&mut st, &mut direct, 48_000, 0.0);
    assert_eq!(direct, [[0.75, 0.25]; 32]);

    st.element_route(access.clone(), true, 0.0, 48_000);
    let mut disconnected = [[0.0; 2]; 32];
    mix_sink(&mut st, &mut disconnected, 48_000, 0.0);
    assert_eq!(disconnected, [[0.0; 2]; 32]);
    assert_eq!(st.element_samples(32).unwrap(), vec![0.5; 32]);

    st.volume = 0.5;
    st.element_route(access.clone(), true, 0.5, 48_000);
    let mut out = [[0.0; 2]; 32];
    mix_sink(&mut st, &mut out, 48_000, 0.0);
    assert_eq!(out, [[0.1875, 0.0625]; 32]);
    assert_eq!(st.element_samples(32).unwrap(), vec![0.25; 32]);

    st.element_route(access, false, 1.0, 48_000);
    let mut suspended = [[0.0; 2]; 32];
    mix_sink(&mut st, &mut suspended, 48_000, 0.0);
    assert_eq!(suspended, [[0.0; 2]; 32]);
    assert!(st.element_samples(32).is_none());
    assert_eq!(st.frames_mixed, 128);
    assert!((st.clock - 128.0 / 48_000.0).abs() < 1e-8);
}

#[test]
fn element_audio_cors_is_silent_from_sample_zero_even_with_previous_gain() {
    for denied_before_attach in [true, false] {
        let access = Arc::new(MediaReadAccess::default());
        let mut st = element_input();
        assert_eq!(st.last_gain, 1.0);
        if denied_before_attach { access.response(false); }
        st.element_route(access.clone(), true, 1.0, 48_000);
        // An unknown decision cannot release the first block either.
        for _ in 0..2 {
            let mut out = [[0.0; 2]; 128];
            mix_sink(&mut st, &mut out, 48_000, 0.0);
            assert_eq!(out[0], [0.0, 0.0]);
            assert_eq!(out, [[0.0; 2]; 128]);
            assert!(st.element_samples(128).is_none());
            access.response(false);
            access.response(true);
        }
        assert_eq!(st.frames_mixed, 256);
    }
}

#[test]
fn element_audio_origin_change_silences_a_running_graph_and_its_history() {
    let mut st = element_input();
    let access = Arc::new(MediaReadAccess::default());
    access.response(true);
    st.element_route(access.clone(), true, 1.0, 24_000);
    let mut out = [[0.0; 2]; 64];
    mix_sink(&mut st, &mut out, 48_000, 0.0);
    assert_eq!(st.element_samples(32).unwrap(), vec![0.5; 32]);
    assert_eq!(out[0], [0.75, 0.25]);
    access.response(false);
    assert!(st.element_samples(32).is_none());
    // The muted sink must neither add anything nor mute another input.
    let mut other = [[0.125; 2]; 64];
    mix_sink(&mut st, &mut other, 48_000, 0.0);
    assert_eq!(other, [[0.125; 2]; 64]);
}

#[test]
fn element_audio_spectrum_resolves_a_known_bin() {
    let samples = crate::wav::tone(8192, 1, 512.0, 0.125, 1.0);
    let bins = element_spectrum(&samples);
    assert_eq!(bins.len(), 512);
    assert!((bins[64] - 0.21).abs() < 1e-5);
    assert!(bins[60] < 1e-5 && bins[68] < 1e-5);
    assert!(element_spectrum(&[0.0; 33]).is_empty());
}
