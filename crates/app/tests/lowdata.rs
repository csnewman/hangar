//! Low Data Mode: when it is on and why, as the settings choose and this
//! Mac's network is, what it says of itself, and how much less often open
//! panels read.

use std::time::Duration;

use hangar_app::lowdata::{self, Why, decide, describe};
use hangar_app::netpath::Path;
use hangar_app::settings::{LowData, Values};

#[test]
fn automatic_follows_the_network_and_the_choice_overrides_it() {
    let free = Path::default();
    let metered = Path {
        metered: true,
        constrained: false,
    };
    let constrained = Path {
        metered: true,
        constrained: true,
    };
    assert_eq!(decide(LowData::Automatic, free), None);
    assert_eq!(decide(LowData::Automatic, metered), Some(Why::Metered));
    assert_eq!(
        decide(LowData::Automatic, constrained),
        Some(Why::Constrained)
    );
    assert_eq!(decide(LowData::On, free), Some(Why::Chosen));
    assert_eq!(decide(LowData::Off, constrained), None);
}

#[test]
fn it_says_whether_it_is_on_and_why() {
    assert_eq!(
        describe(Some(Why::Metered), LowData::Automatic),
        "On: this Mac's network is metered (Personal Hotspot or cellular)."
    );
    assert_eq!(
        describe(Some(Why::Constrained), LowData::Automatic),
        "On: macOS's Low Data Mode is on for this network."
    );
    assert_eq!(describe(Some(Why::Chosen), LowData::On), "On.");
    assert_eq!(describe(None, LowData::Off), "Off.");
    assert_eq!(
        describe(None, LowData::Automatic),
        "Off: this Mac's network is not metered."
    );
}

#[test]
fn panels_read_less_often_while_it_is_on() {
    let v: Values = serde_json::from_str("{}").unwrap();
    assert_eq!(v.low_data, LowData::Automatic);
    let v: Values = serde_json::from_str(r#"{"low_data": "off"}"#).unwrap();
    assert_eq!(v.low_data, LowData::Off);

    lowdata::choose(LowData::On);
    assert_eq!(lowdata::choice(), LowData::On);
    assert!(lowdata::on());
    assert_eq!(lowdata::every(Duration::from_secs(2)), lowdata::PANEL_EVERY);
    assert_eq!(
        lowdata::every(Duration::from_secs(30)),
        Duration::from_secs(30)
    );
    lowdata::choose(LowData::Off);
    assert!(!lowdata::on());
    assert_eq!(
        lowdata::every(Duration::from_secs(2)),
        Duration::from_secs(2)
    );
}
