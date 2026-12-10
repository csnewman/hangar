//! Low Data Mode: while it is on, the app spends less of the network on
//! what is not in front of the person. Terminals out of sight for a while
//! pause and catch up when shown (termview, termconn), the desktop is sent
//! as JPEG at a few frames a second (rfb), the latency is timed less often
//! and not while the app is in the background, and open panels read what
//! they show less often. The settings choose it: Automatic follows this
//! Mac's network (netpath), on while macOS's Low Data Mode is on for it or
//! while it is metered (Personal Hotspot, cellular).

use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use gpui::App;

use crate::netpath::Path;
use crate::settings::LowData;

/// The settings' choice, kept where any thread reads it.
static CHOICE: AtomicU8 = AtomicU8::new(0);

/// How long a terminal out of sight runs on before it pauses.
pub const PAUSE_AFTER: Duration = Duration::from_secs(30);

/// How often the latency is timed while it is on.
pub const LATENCY_EVERY: Duration = Duration::from_secs(30);

/// The least wait between an open panel's reads while it is on.
pub const PANEL_EVERY: Duration = Duration::from_secs(10);

/// The desktop's frames while it is on: one at most in this long, as JPEG
/// of this quality (Tight's levels, 0 to 9).
pub const FRAME_EVERY: Duration = Duration::from_millis(200);
pub const JPEG_QUALITY: u8 = 4;

/// How often the network is looked at for the mode coming or going.
const WATCH_EVERY: Duration = Duration::from_secs(2);

/// Why it is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// The settings say On.
    Chosen,
    /// macOS's Low Data Mode is on for the network.
    Constrained,
    /// The network is metered: Personal Hotspot, cellular.
    Metered,
}

/// Whether it is on, with this choice on this network, and why.
pub fn decide(choice: LowData, path: Path) -> Option<Why> {
    match choice {
        LowData::On => Some(Why::Chosen),
        LowData::Off => None,
        LowData::Automatic if path.constrained => Some(Why::Constrained),
        LowData::Automatic if path.metered => Some(Why::Metered),
        LowData::Automatic => None,
    }
}

/// What the settings and the connection's details say of it.
pub fn describe(why: Option<Why>, choice: LowData) -> &'static str {
    match (why, choice) {
        (Some(Why::Chosen), _) => "On.",
        (Some(Why::Constrained), _) => "On: macOS's Low Data Mode is on for this network.",
        (Some(Why::Metered), _) => {
            "On: this Mac's network is metered (Personal Hotspot or cellular)."
        }
        (None, LowData::Off) => "Off.",
        (None, _) => "Off: this Mac's network is not metered.",
    }
}

/// Takes the settings' choice.
pub fn choose(choice: LowData) {
    let n = match choice {
        LowData::Automatic => 0,
        LowData::On => 1,
        LowData::Off => 2,
    };
    CHOICE.store(n, Ordering::Relaxed);
}

/// The settings' choice.
pub fn choice() -> LowData {
    match CHOICE.load(Ordering::Relaxed) {
        1 => LowData::On,
        2 => LowData::Off,
        _ => LowData::Automatic,
    }
}

/// Whether it is on, and why.
pub fn why() -> Option<Why> {
    decide(choice(), crate::netpath::path())
}

pub fn on() -> bool {
    why().is_some()
}

/// How long a panel that reads every `every` waits between reads, in the
/// mode as it is.
pub fn every(every: Duration) -> Duration {
    if on() { every.max(PANEL_EVERY) } else { every }
}

/// Draws the windows again whenever the mode comes or goes with the
/// network, so what shows it (the status bar, the settings) keeps up.
pub fn watch(cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut was = why();
        loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            let now = why();
            if now != was {
                was = now;
                cx.update(|cx| cx.refresh_windows());
            }
        }
    })
    .detach();
}
