//! How long the way to an environment and back takes: a request to its
//! Code service, which answers ping at once, timed every few seconds
//! through Hangar's server and the environment's worker, and rated by how
//! typing over it will feel.

use std::time::{Duration, Instant};

use gpui::{App, AsyncApp, Entity, Task, WeakEntity};
use serde_json::json;

use crate::model::Tone;
use crate::workspace::{State, Workspace};

/// How often the way is timed.
pub const EVERY: Duration = Duration::from_secs(5);

/// How long a ping may take before it counts as not answered: a stalled
/// connection's ping comes back only once the stall ends, and its time says
/// nothing of typing over it.
pub const PATIENCE: Duration = Duration::from_secs(5);

/// A time's rating, as the web UI's status bar has it: under 150 ms good,
/// under 400 ms slow, else bad; with the signal icon it shows.
pub fn rating(ms: f64) -> (Tone, &'static str) {
    if ms < 150. {
        (Tone::Good, "signal-high")
    } else if ms < 400. {
        (Tone::Busy, "signal-medium")
    } else {
        (Tone::Bad, "signal-low")
    }
}

/// How often the way is timed: less often in Low Data Mode.
pub fn every() -> Duration {
    if crate::lowdata::on() {
        crate::lowdata::LATENCY_EVERY
    } else {
        EVERY
    }
}

/// Times the workspace's connection every few seconds while it is up
/// (every()), handing each time, in milliseconds, to took: None while it
/// is not up or the request fails. In Low Data Mode it is not timed while
/// the app is in the background, once a time has been taken. Ends when the
/// view it reports to goes.
pub fn watch<V: 'static>(
    workspace: Entity<Workspace>,
    view: WeakEntity<V>,
    took: impl Fn(&mut V, Option<f64>, &mut gpui::Context<V>) + 'static,
    cx: &mut App,
) -> Task<()> {
    cx.spawn(async move |cx: &mut AsyncApp| {
        // When it was last timed, and whether a time has been taken.
        let mut timed: Option<Instant> = None;
        let mut taken = false;
        loop {
            let low = crate::lowdata::on();
            let behind = low && cx.update(|cx| cx.active_window().is_none());
            // Looked at every EVERY, timed once every() has gone by; in
            // the background too until a time is taken, so there is one to
            // show.
            let due = timed.is_none_or(|t| t.elapsed() + EVERY / 2 >= every());
            if (behind && taken) || !due {
                cx.background_executor().timer(EVERY).await;
                continue;
            }
            let code = workspace.read_with(cx, |w, _| {
                matches!(w.state(), State::Ready)
                    .then(|| w.primary())
                    .flatten()
            });
            let ms = match code {
                Some(code) => {
                    let start = Instant::now();
                    // A ping sent: until the connection is up, it is looked
                    // at every EVERY.
                    timed = Some(start);
                    let call = code.call("ping", json!({}));
                    let limit = cx.background_executor().timer(PATIENCE);
                    within(limit, call)
                        .await
                        .and_then(Result::ok)
                        .map(|_| start.elapsed().as_secs_f64() * 1000.)
                }
                None => None,
            };
            taken |= ms.is_some();
            if view.update(cx, |v, cx| took(v, ms, cx)).is_err() {
                return;
            }
            cx.background_executor().timer(EVERY).await;
        }
    })
}

/// What f gives, unless limit ends first.
async fn within<T>(limit: impl Future<Output = ()>, f: impl Future<Output = T>) -> Option<T> {
    let mut f = std::pin::pin!(f);
    let mut limit = std::pin::pin!(limit);
    std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(v));
        }
        if limit.as_mut().poll(cx).is_ready() {
            return std::task::Poll::Ready(None);
        }
        std::task::Poll::Pending
    })
    .await
}
