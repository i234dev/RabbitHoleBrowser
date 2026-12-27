//! A trace replayed the way a page would run it: the client on this thread,
//! the service on its own, a socket between them and every picture brought
//! back through a shared block.
use crate::client::{Client, Remote};
use crate::loopback;
use crate::service::{self, Budgets, End, Watchdog};
use crate::trace::{Create, Record, Trace};
use crate::wire::Batch;
use crate::Context;
use std::sync::Arc;

/// Makes the service's context, on the service's thread.
pub type Factory = Box<dyn FnMut(&Create) -> Option<Context> + Send>;

/// Runs `trace`, calling `frame(width, height, pixels)` when each frame is
/// done: with its picture, or without `picture` with one pixel of it, which is
/// still a wait for the drawing. GL errors are part of what was recorded.
pub fn replay(
    trace: Trace<'_>,
    factory: Factory,
    watchdog: Arc<dyn Watchdog>,
    picture: bool,
    frame: &mut dyn FnMut(u32, u32, &[u8]),
) -> Result<(), String> {
    let (client_end, service_end) = loopback::pair().map_err(|e| format!("socket pair: {e}"))?;
    let thread = service::spawn(Box::new(service_end), factory, Arc::new(Budgets::default()), watchdog)
        .map_err(|e| format!("service thread: {e}"))?;
    let client = Client::new(Box::new(client_end));
    let result = client
        .create(&trace.create)
        .map_err(|e| format!("create: {e:?}"))
        .and_then(|(mut context, line)| run(trace, &mut context, &line, picture, frame));
    client.shut_down();
    match (result, thread.join()) {
        (Ok(()), Ok(End::Closed)) => Ok(()),
        (Ok(()), end) => Err(format!("the service ended with {end:?}")),
        (Err(error), end) => Err(format!("{error} (the service ended with {end:?})")),
    }
}

fn run(
    trace: Trace<'_>,
    context: &mut Context,
    line: &Remote,
    picture: bool,
    frame: &mut dyn FnMut(u32, u32, &[u8]),
) -> Result<(), String> {
    let lost = |line: &Remote| line.lost().map_or(Ok(()), |why| Err(format!("context lost: {why:?}")));
    for record in trace {
        match record.map_err(|e| e.to_string())? {
            Record::Batch { commands, payload } => {
                for command in Batch::new(commands, Some(&payload)).map_err(|e| e.to_string())? {
                    let _ = line.execute(context, command.map_err(|e| e.to_string())?);
                }
            }
            Record::Resize { width, height } => {
                let _ = line.resize(context, width, height);
            }
            Record::Present => {
                let pixels = if picture {
                    line.present(context, true).map_err(|why| format!("present: {why:?}"))?.unwrap_or_default()
                } else {
                    let pixel = context.read_pixels(0, 0, 1, 1).map_err(|e| format!("read: {e}"))?;
                    line.present(context, false).map_err(|why| format!("present: {why:?}"))?;
                    pixel
                };
                let (width, height) = context.dimensions();
                frame(width, height, &pixels);
            }
        }
        lost(line)?;
    }
    Ok(())
}
