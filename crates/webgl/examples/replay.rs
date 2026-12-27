//! Runs a WebGL trace and prints, for every frame, the time it took and a hash
//! of its picture.
//!
//! replay TRACE [--frames A..B] [--loop N] [--dump DIR] [--gles] [--service] [--no-picture]
//!
//! `--gles` draws on the GPU (feature `gles`), without it the software renderer
//! draws. Every frame waits for its drawing.
//!
//! `--service` runs the trace as a page would: client and service on their own
//! threads over a socket, each frame waiting for its picture through shared
//! memory. `--no-picture` reads one pixel instead of the picture, which shows what
//! bringing it back costs.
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
fn make_context(create: &Create, gles: bool) -> Result<Context, String> {
    if gles {
        let mut context = gles_context(create)?;
        create.set_channels(&mut context);
        return Ok(context);
    }
    create.context().map_err(|e| e.to_string())
}

#[cfg(feature = "gles")]
fn gles_context(create: &Create) -> Result<Context, String> {
    let options = rabbithole_webgl::gles::Options { allow_shortfalls: true, ..Default::default() };
    rabbithole_webgl::gles::context(create.width, create.height, create.version == 2, options)
}
#[cfg(not(feature = "gles"))]
fn gles_context(_: &Create) -> Result<Context, String> {
    Err("built without the feature gles".into())
}

struct Options {
    trace: PathBuf,
    frames: std::ops::Range<u64>,
    loops: u32,
    dump: Option<PathBuf>,
    gles: bool,
    service: bool,
    picture: bool,
}

fn options() -> Option<Options> {
    let mut args = std::env::args_os().skip(1);
    let mut trace = None;
    let (mut frames, mut loops, mut dump) = (0..u64::MAX, 1, None);
    let (mut gles, mut service, mut picture) = (false, false, true);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--frames") => {
                let value = args.next()?.into_string().ok()?;
                let (a, b) = value.split_once("..")?;
                frames = if a.is_empty() { 0 } else { a.parse().ok()? }..if b.is_empty() { u64::MAX } else { b.parse().ok()? };
            }
            Some("--loop") => loops = args.next()?.to_str()?.parse().ok()?,
            Some("--dump") => dump = Some(PathBuf::from(args.next()?)),
            Some("--gles") => gles = true,
            Some("--service") => service = true,
            Some("--no-picture") => picture = false,
            _ if trace.is_none() => trace = Some(PathBuf::from(arg)),
            _ => return None,
        }
    }
    Some(Options { trace: trace?, frames, loops, dump, gles, service, picture })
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
        let (mut frame, mut shown, mut total) = (0u64, 0u64, 0.0);
        let mut failed = None;
        let mut start = Instant::now();
        let mut done = |width: u32, height: u32, picture: &[u8]| {
            let millis = start.elapsed().as_secs_f64() * 1e3;
            if options.frames.contains(&frame) {
                println!("pass {pass} frame {frame} {width}x{height} {millis:.3} ms {:016x}", hash(picture));
                (shown, total) = (shown + 1, total + millis);
                if let Some(dir) = options.dump.as_ref().filter(|_| pass == 0 && options.picture) {
                    let path = dir.join(format!("frame-{frame}-{width}x{height}.rgba"));
                    failed = std::fs::write(path, picture).err().or(failed.take());
                }
            }
            frame += 1;
            start = Instant::now();
        };
        if options.service {
            through_service(trace, options.gles, options.picture, &mut done)?;
        } else {
            let mut context = make_context(&trace.create, options.gles)?;
            let mut lost = None;
            trace.replay(&mut context, |context| {
                let (width, height) = context.dimensions();
                match if options.picture { context.picture() } else { context.read_pixels(0, 0, 1, 1) } {
                    Ok(picture) => done(width, height, &picture),
                    Err(error) => lost = Some(error.to_string()),
                }
            })?;
            if let Some(error) = lost {
                return Err(error.into());
            }
        }
        if let Some(error) = failed {
            return Err(error.into());
        }
        println!("pass {pass}: {shown} frames, {total:.3} ms");
    }
    Ok(())
}

/// What the service draws with.
#[cfg(unix)]
fn service_factory(gles: bool) -> rabbithole_webgl::service_replay::Factory {
    // The service sets the channels itself, on the connection thread.
    if gles {
        Box::new(|create| gles_context(create).map_err(|error| eprintln!("replay: {error}")).ok())
    } else {
        Box::new(|create| create.context().ok())
    }
}

#[cfg(unix)]
fn through_service(trace: Trace<'_>, gles: bool, picture: bool, done: &mut dyn FnMut(u32, u32, &[u8])) -> Result<(), String> {
    use rabbithole_webgl::service::TimerWatchdog;
    // As the GPU process does: one command that takes this long ends it.
    let watchdog = TimerWatchdog::new(std::time::Duration::from_secs(4), || {
        eprintln!("replay: the watchdog fired: one job went 4 s without progress");
        std::process::exit(75);
    })
    .ok_or("watchdog thread")?;
    rabbithole_webgl::service_replay::replay(trace, service_factory(gles), std::sync::Arc::new(watchdog), picture, done)
}
#[cfg(not(unix))]
fn through_service(_: Trace<'_>, _: bool, _: bool, _: &mut dyn FnMut(u32, u32, &[u8])) -> Result<(), String> {
    Err("--service needs a Unix system".into())
}

fn main() -> ExitCode {
    let Some(options) = options() else {
        eprintln!("usage: replay TRACE [--frames A..B] [--loop N] [--dump DIR] [--gles] [--service] [--no-picture]");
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
