//! Runs a WebGL trace and prints, for every frame, the time it took and a hash
//! of its picture.
//!
//! replay TRACE [--frames A..B] [--loop N] [--dump DIR]
//!
//! `--frames` limits what is reported and dumped (the first frame is 0, B is
//! not included); the frames before still run. `--dump` writes each picture as
//! plain RGBA bytes, top row first, to DIR/frame-N-WxH.rgba.
use rabbithole_webgl::trace::{Create, Trace};
use rabbithole_webgl::Context;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

/// The one place that chooses what draws.
fn make_context(create: &Create) -> Result<Context, rabbithole_webgl::Error> {
    create.context()
}

struct Options {
    trace: PathBuf,
    frames: std::ops::Range<u64>,
    loops: u32,
    dump: Option<PathBuf>,
}

fn options() -> Option<Options> {
    let mut args = std::env::args_os().skip(1);
    let mut trace = None;
    let (mut frames, mut loops, mut dump) = (0..u64::MAX, 1, None);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--frames") => {
                let value = args.next()?.into_string().ok()?;
                let (a, b) = value.split_once("..")?;
                frames = if a.is_empty() { 0 } else { a.parse().ok()? }..if b.is_empty() { u64::MAX } else { b.parse().ok()? };
            }
            Some("--loop") => loops = args.next()?.to_str()?.parse().ok()?,
            Some("--dump") => dump = Some(PathBuf::from(args.next()?)),
            _ if trace.is_none() => trace = Some(PathBuf::from(arg)),
            _ => return None,
        }
    }
    Some(Options { trace: trace?, frames, loops, dump })
}

/// FNV-1a, 64 bit.
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
}

fn run(options: &Options) -> Result<(), Box<dyn std::error::Error>> {
    let bytes = std::fs::read(&options.trace)?;
    if let Some(dir) = &options.dump {
        std::fs::create_dir_all(dir)?;
    }
    for pass in 0..options.loops {
        let trace = Trace::parse(&bytes)?;
        let mut context = make_context(&trace.create)?;
        let (mut frame, mut shown, mut total) = (0u64, 0u64, 0.0);
        let mut failed = None;
        let mut start = Instant::now();
        trace.replay(&mut context, |context| {
            let picture = context.framebuffer_rgba();
            let millis = start.elapsed().as_secs_f64() * 1e3;
            if options.frames.contains(&frame) {
                let (width, height) = context.dimensions();
                println!("pass {pass} frame {frame} {width}x{height} {millis:.3} ms {:016x}", hash(picture));
                (shown, total) = (shown + 1, total + millis);
                if let Some(dir) = options.dump.as_ref().filter(|_| pass == 0) {
                    let path = dir.join(format!("frame-{frame}-{width}x{height}.rgba"));
                    failed = std::fs::write(path, picture).err().or(failed.take());
                }
            }
            frame += 1;
            start = Instant::now();
        })?;
        if let Some(error) = failed {
            return Err(error.into());
        }
        println!("pass {pass}: {shown} frames, {total:.3} ms");
    }
    Ok(())
}

fn main() -> ExitCode {
    let Some(options) = options() else {
        eprintln!("usage: replay TRACE [--frames A..B] [--loop N] [--dump DIR]");
        return ExitCode::from(2);
    };
    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("replay: {error}");
            ExitCode::FAILURE
        }
    }
}
