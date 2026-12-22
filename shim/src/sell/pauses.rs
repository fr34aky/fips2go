//! Why selling pauses by itself (`docs/selling-internet.md`, *Pauses*):
//! the Wi-Fi sold on left, the uplink lost or only one roaming, the
//! battery low, the phone hot. The app says how the phone is ([`Phone`]),
//! the session's look around knows whether it is on the Wi-Fi sold on;
//! selling pauses once a reason has held for [`HELD_FOR`], and resumes as
//! soon as none holds.

use std::time::{Duration, Instant};

/// How long a reason holds before selling pauses for it: the node rebound
/// (its Wi-Fi gone for a second or two), or the uplink's validation lost
/// for a moment, pause nothing. Shorter in tests.
pub const HELD_FOR: Duration = if cfg!(test) { Duration::from_secs(1) } else { Duration::from_secs(10) };

/// Android's thermal statuses (`PowerManager.THERMAL_STATUS_*`): selling
/// pauses at severe, and goes on once the phone is below moderate.
const MODERATE: u8 = 2;
const SEVERE: u8 = 3;

/// The battery level selling pauses below, where the session names none.
pub const BATTERY: u8 = 30;

/// A reason to pause, as `status` names it (`paused_for`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    /// Not on the Wi-Fi sold on.
    Wifi,
    /// No network with the internet.
    Uplink,
    /// Only a mobile network while roaming, which the owner did not allow.
    Roaming,
    /// The battery below the owner's level, and not charging.
    Battery,
    /// The phone severely hot, until it cools.
    Heat,
}

/// How the phone is, as the app says (`sell("phone", …)`).
#[derive(Clone, Debug, Default, PartialEq, serde::Deserialize)]
pub struct Phone {
    #[serde(default)]
    pub uplink: Uplink,
    /// In percent, where Android says it.
    #[serde(default)]
    pub battery: Option<u8>,
    #[serde(default)]
    pub charging: bool,
    /// Android's thermal status: 0 (none) to 6 (shutdown).
    #[serde(default)]
    pub thermal: u8,
}

/// The networks with the internet the phone has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Uplink {
    /// One not roaming.
    #[default]
    Yes,
    /// Only mobile networks, roaming.
    Roaming,
    None,
}

/// What the owner decided, as the session was started with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// The battery level selling pauses below, unless charging: 0 never.
    pub battery: u8,
    /// Whether mobile data may be sold while roaming.
    pub roaming: bool,
}

/// The reasons that hold, for a phone as `phone` is, on the Wi-Fi sold on
/// or not (`wifi`), with the owner's `rules`, where selling is paused now
/// for `paused_for` (heat holds until the phone cools).
pub fn why(phone: &Phone, wifi: bool, rules: Rules, paused_for: &[Why]) -> Vec<Why> {
    let mut why = Vec::new();
    if !wifi {
        why.push(Why::Wifi);
    }
    match phone.uplink {
        Uplink::None => why.push(Why::Uplink),
        Uplink::Roaming if !rules.roaming => why.push(Why::Roaming),
        _ => {}
    }
    if !phone.charging && phone.battery.is_some_and(|level| level < rules.battery) {
        why.push(Why::Battery);
    }
    if phone.thermal >= SEVERE || (phone.thermal >= MODERATE && paused_for.contains(&Why::Heat)) {
        why.push(Why::Heat);
    }
    why
}

/// What selling is to do.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Pause,
    Resume,
    Stay,
}

/// Since when each reason holds, and why selling is paused.
#[derive(Debug, Default)]
pub struct Pacer {
    since: Vec<(Why, Instant)>,
    paused_for: Vec<Why>,
}

impl Pacer {
    /// Why selling is paused: none while it is not, or while it is paused
    /// for no reason of these (as the app left it).
    pub fn paused_for(&self) -> &[Why] {
        &self.paused_for
    }

    /// What to do at `now`, with the reasons `why` that hold, the service
    /// `paused` or not: pause once one of them has held for [`HELD_FOR`];
    /// resume once none holds, unless the app paused it (`held`), which
    /// resumes it itself.
    pub fn next(&mut self, why: &[Why], paused: bool, held: bool, now: Instant) -> Step {
        self.since.retain(|(reason, _)| why.contains(reason));
        for reason in why {
            if !self.since.iter().any(|(holding, _)| holding == reason) {
                self.since.push((*reason, now));
            }
        }
        if paused && held {
            self.paused_for.clear();
            return Step::Stay;
        }
        if paused {
            self.paused_for = why.to_vec();
            return if why.is_empty() { Step::Resume } else { Step::Stay };
        }
        if self.since.iter().any(|(_, at)| now.saturating_duration_since(*at) >= HELD_FOR) {
            self.paused_for = why.to_vec();
            return Step::Pause;
        }
        self.paused_for.clear();
        Step::Stay
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RULES: Rules = Rules { battery: 30, roaming: false };

    fn phone(uplink: Uplink, battery: u8, charging: bool, thermal: u8) -> Phone {
        Phone { uplink, battery: Some(battery), charging, thermal }
    }

    /// Each reason, as the phone is and the owner decided.
    #[test]
    fn each_reason_holds_as_the_phone_is() {
        let well = phone(Uplink::Yes, 80, false, 0);
        assert_eq!(why(&well, true, RULES, &[]), [], "nothing to pause for");
        assert_eq!(why(&Phone::default(), true, RULES, &[]), [], "a phone not told of yet");
        assert_eq!(why(&well, false, RULES, &[]), [Why::Wifi]);
        assert_eq!(why(&phone(Uplink::None, 80, false, 0), true, RULES, &[]), [Why::Uplink]);
        assert_eq!(why(&phone(Uplink::Roaming, 80, false, 0), true, RULES, &[]), [Why::Roaming]);
        let roaming = Rules { roaming: true, ..RULES };
        assert_eq!(why(&phone(Uplink::Roaming, 80, false, 0), true, roaming, &[]), [], "roaming allowed");
        assert_eq!(why(&phone(Uplink::Yes, 29, false, 0), true, RULES, &[]), [Why::Battery]);
        assert_eq!(why(&phone(Uplink::Yes, 30, false, 0), true, RULES, &[]), [], "at the level, not below it");
        assert_eq!(why(&phone(Uplink::Yes, 5, true, 0), true, RULES, &[]), [], "charging");
        let never = Rules { battery: 0, ..RULES };
        assert_eq!(why(&phone(Uplink::Yes, 1, false, 0), true, never, &[]), [], "no level set");
        assert_eq!(why(&phone(Uplink::Yes, 80, false, SEVERE), true, RULES, &[]), [Why::Heat]);
        assert_eq!(why(&phone(Uplink::Yes, 80, false, MODERATE), true, RULES, &[]), [], "warm, not hot");
        assert_eq!(
            why(&phone(Uplink::Yes, 80, false, MODERATE), true, RULES, &[Why::Heat]),
            [Why::Heat],
            "not cooled yet"
        );
        assert_eq!(why(&phone(Uplink::Yes, 80, false, 1), true, RULES, &[Why::Heat]), [], "cooled");
        assert_eq!(
            why(&phone(Uplink::None, 10, false, SEVERE), false, RULES, &[]),
            [Why::Wifi, Why::Uplink, Why::Battery, Why::Heat]
        );
    }

    /// A reason pauses once it held for a while, not at once: the node
    /// rebound pauses nothing.
    #[test]
    fn a_reason_pauses_once_it_held() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        let tick = HELD_FOR / 4;
        assert_eq!(pacer.next(&[Why::Wifi], false, false, start), Step::Stay);
        assert_eq!(pacer.next(&[], false, false, start + tick), Step::Stay, "back");
        assert_eq!(pacer.next(&[Why::Wifi], false, false, start + 2 * tick), Step::Stay);
        assert_eq!(pacer.next(&[Why::Wifi], false, false, start + 5 * tick), Step::Stay, "since 3 ticks only");
        assert_eq!(pacer.paused_for(), []);
        assert_eq!(pacer.next(&[Why::Wifi], false, false, start + 6 * tick), Step::Pause);
        assert_eq!(pacer.paused_for(), [Why::Wifi]);
    }

    /// Paused, selling says why while any reason holds, and resumes once
    /// none does, at once.
    #[test]
    fn a_pause_lasts_while_any_reason_holds() {
        let start = Instant::now();
        let mut pacer = Pacer::default();
        pacer.next(&[Why::Battery], false, false, start);
        assert_eq!(pacer.next(&[Why::Battery], false, false, start + HELD_FOR), Step::Pause);
        let later = start + HELD_FOR + Duration::from_secs(2);
        assert_eq!(pacer.next(&[Why::Battery, Why::Heat], true, false, later), Step::Stay);
        assert_eq!(pacer.paused_for(), [Why::Battery, Why::Heat]);
        assert_eq!(pacer.next(&[Why::Heat], true, false, later + Duration::from_secs(2)), Step::Stay, "still hot");
        assert_eq!(pacer.paused_for(), [Why::Heat]);
        assert_eq!(pacer.next(&[], true, false, later + Duration::from_secs(4)), Step::Resume);
        assert_eq!(pacer.paused_for(), []);
    }

    /// A pause the app left (the node gone, and back) is resumed where no
    /// reason holds, and kept where one does; one the app holds, not.
    #[test]
    fn a_pause_left_by_the_app_goes_on_as_the_phone_is() {
        let now = Instant::now();
        assert_eq!(Pacer::default().next(&[], true, false, now), Step::Resume);
        let mut pacer = Pacer::default();
        assert_eq!(pacer.next(&[Why::Wifi], true, false, now), Step::Stay, "not on the Wi-Fi yet");
        assert_eq!(pacer.paused_for(), [Why::Wifi]);
        let mut pacer = Pacer::default();
        assert_eq!(pacer.next(&[], true, true, now), Step::Stay, "the app's, halting");
        assert_eq!(pacer.next(&[Why::Wifi], true, true, now + HELD_FOR), Step::Stay);
        assert_eq!(pacer.paused_for(), [], "for none of these");
    }

    /// What the app says, as it says it.
    #[test]
    fn the_phone_is_read_as_the_app_says_it() {
        let read: Phone =
            serde_json::from_str(r#"{"uplink":"roaming","battery":42,"charging":true,"thermal":3}"#).unwrap();
        assert_eq!(read, phone(Uplink::Roaming, 42, true, 3));
        assert_eq!(serde_json::from_str::<Phone>("{}").unwrap(), Phone::default());
        assert!(serde_json::from_str::<Phone>(r#"{"uplink":"maybe"}"#).is_err());
        assert_eq!(serde_json::to_value([Why::Wifi, Why::Heat]).unwrap(), serde_json::json!(["wifi", "heat"]));
    }
}
