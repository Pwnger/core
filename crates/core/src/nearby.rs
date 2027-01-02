//! §11: whom of the people nearby to come to, and when. One rule for Wi-Fi and Bluetooth on every
//! platform: the platform only hears beacons and carries bytes.

use std::time::{Duration, Instant};

use msgr_net::crypto::random;

use crate::client::{Client, Event, Result, now_ms};
use crate::files::SMALL;

/// The name of a device. It changes, or it would be possible to follow a person through the crowd.
pub type PeerId = [u8; 8];

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Near {
    #[default]
    Lan,
    Bluetooth,
}

/// Phones change their Bluetooth addresses about as often.
const NAME_LIVES: Duration = Duration::from_secs(15 * 60);
/// So many neighbours are remembered: beacons with invented names must not take all the memory.
const NEIGHBOURS: usize = 512;
/// So many usual pauses after the last exchange a neighbour still counts as being nearby.
const STAYS: u32 = 5;

impl Near {
    /// The pause between visits when there is nothing new to tell.
    fn gap(self) -> Duration {
        Duration::from_secs(match self {
            Self::Lan => 8,
            Self::Bluetooth => 20,
        })
    }

    /// A letter that a neighbour may lack does not wait for the usual pause: along a chain of phones the pauses add up.
    /// The more neighbours, the longer the pause with each: the letter spreads by many ways then, and nobody has to
    /// make more visits.
    fn soon(self, neighbours: usize) -> Duration {
        let pause = Duration::from_secs(match self {
            Self::Lan => 1,
            Self::Bluetooth => 4,
        });
        pause * (neighbours as u32 / 2).max(1)
    }

    /// The longest conversation. Whoever began it cuts it off a little later: what has come by then is still to be taken.
    pub(crate) fn lasts(self) -> Duration {
        Duration::from_secs(match self {
            Self::Lan => 110,
            Self::Bluetooth => 290,
        })
    }

    /// The most bytes to give in one conversation. Bluetooth carries tens of kilobytes a second and
    /// breaks easily: half a megabyte is half a minute of it.
    pub(crate) fn most(self) -> usize {
        match self {
            Self::Lan => 4 << 20,
            Self::Bluetooth => 512 << 10,
        }
    }

    /// The most hashes named in one conversation.
    pub(crate) fn list(self) -> usize {
        match self {
            Self::Lan => 32_767,
            Self::Bluetooth => 16_383,
        }
    }

    /// A larger attachment waits for Wi-Fi or for the internet.
    pub(crate) fn attachment(self) -> usize {
        match self {
            Self::Lan => SMALL,
            Self::Bluetooth => 1 << 20,
        }
    }
}

/// Calls by one way that have led to nothing yet. Wi-Fi that does not let two phones talk must not
/// keep Bluetooth waiting.
#[derive(Default)]
struct Calls {
    last: Option<Instant>,
    fails: u32,
}

pub(crate) struct Neighbour {
    /// When we last talked or heard them for the first time.
    last: Instant,
    /// Until then they count as being nearby.
    stays: Option<Instant>,
    /// Our newest letter when we last talked.
    told: u64,
    lan: Calls,
    bluetooth: Calls,
}

impl Neighbour {
    fn new() -> Self {
        let calls = Calls::default;
        Self { last: Instant::now(), stays: None, told: 0, lan: calls(), bluetooth: calls() }
    }

    fn calls(&mut self, via: Near) -> &mut Calls {
        match via {
            Near::Lan => &mut self.lan,
            Near::Bluetooth => &mut self.bluetooth,
        }
    }
}

impl Client {
    pub fn nearby_name(&self) -> Result<PeerId> {
        let mut live = self.live();
        // By both clocks: one stands still while the computer sleeps, the other can be set.
        if let Some((name, since, at)) = live.name
            && since.elapsed() < NAME_LIVES
            && u128::from(now_ms().abs_diff(at)) < NAME_LIVES.as_millis()
        {
            return Ok(name);
        }
        let fresh = random()?;
        live.name = Some((fresh, Instant::now(), now_ms()));
        Ok(fresh)
    }

    /// The people around are others now: for them we are somebody new.
    pub fn move_on(&self) {
        self.live().name = None;
    }

    pub(crate) fn count_talk(&self, interface: &str) {
        let mut live = self.live();
        // A group of phones may get a new name of the interface every time.
        if live.talks.len() >= 64 && !live.talks.contains_key(interface) {
            live.talks.clear();
        }
        *live.talks.entry(interface.to_owned()).or_default() += 1;
    }

    /// How many rounds of conversation there have been over this network interface: a group of phones where nobody talks is of
    /// no use, and the ordinary Wi-Fi beside it says nothing about that.
    pub fn talks(&self, interface: &str) -> u64 {
        self.live().talks.get(interface).copied().unwrap_or_default()
    }

    /// We hear a neighbour. `true` — it is time to come to them.
    ///
    /// Whoever has the smaller name begins, or both would connect towards each other. But the other
    /// one does not wait forever: it begins when it has a letter, or when nobody comes for long —
    /// then they may not hear us.
    pub fn hears(&self, via: Near, peer: PeerId) -> bool {
        let Ok(own) = self.nearby_name() else { return false };
        if own == peer {
            return false;
        }
        let mut live = self.live();
        let (newest, soon) = (live.newest, via.soon(live.nearby));
        // So are receipts, as soon as they may be named: see `hush`.
        let now = Instant::now();
        let due = live.acks.iter().any(|c| live.hush.get(c).is_none_or(|(_, until)| *until <= now));
        let first = own < peer;
        let Some(n) = live.near.get_mut(&peer) else {
            if live.near.len() >= NEIGHBOURS {
                live.near.retain(|_, n| n.stays.is_some());
            }
            if live.near.len() >= NEIGHBOURS {
                return false;
            }
            live.near.insert(peer, Neighbour::new());
            return first;
        };
        let (last, news) = (n.last, due || newest > n.told);
        let calls = n.calls(via);
        let usual = via.gap() * if first { 1 } else { 2 };
        let wait = if news { (soon * (1 << calls.fails.min(4))).min(usual) } else { usual };
        let go = calls.last.map_or(last, |at| at.max(last)).elapsed() >= wait;
        if go {
            *calls = Calls { last: Some(Instant::now()), fails: calls.fails + 1 };
        }
        go
    }

    /// `told` — our newest letter that they surely have; `None` — nothing has been confirmed yet.
    pub(crate) fn talked(&self, via: Near, peer: PeerId, told: Option<u64>) {
        {
            let mut live = self.live();
            // Whoever comes under a new name every time must not fill the list.
            if live.near.len() >= NEIGHBOURS && !live.near.contains_key(&peer) {
                live.near.retain(|_, n| n.stays.is_some());
                if live.near.len() >= NEIGHBOURS {
                    return;
                }
            }
            let n = live.near.entry(peer).or_insert_with(Neighbour::new);
            n.last = Instant::now();
            n.stays = n.stays.max(Some(n.last + via.gap() * STAYS));
            if let Some(told) = told {
                (n.told, n.calls(via).fails) = (told, 0);
            }
        }
        self.count_nearby();
    }

    /// Forgets those who have not been heard of for long.
    pub(crate) fn count_nearby(&self) {
        let news = {
            let mut live = self.live();
            let long = Near::Bluetooth.gap() * STAYS;
            live.near.retain(|_, n| n.last.elapsed() < long);
            let stays = |n: &&Neighbour| n.stays.is_some_and(|until| Instant::now() < until);
            let now = live.near.values().filter(stays).count();
            std::mem::replace(&mut live.nearby, now) != now
        };
        if news {
            self.errands.set_nearby(self.live().nearby);
            self.emit(Event::Status);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{friends, setup};

    #[test]
    fn either_side_may_begin() {
        let (_dir, a, _b) = friends("begin");
        a.live().name = Some(([5; 8], Instant::now(), now_ms()));
        let (less, more) = ([1; 8], [9; 8]);
        let ago = |peer: PeerId, secs: u64| {
            let at = Instant::now() - Duration::from_secs(secs);
            let mut live = a.live();
            let n = live.near.get_mut(&peer).unwrap();
            (n.last, n.bluetooth.last, n.lan.last) = (at, Some(at), Some(at));
        };
        let hears = |peer| a.hears(Near::Bluetooth, peer);
        assert!(!hears([5; 8]), "our own beacon");
        assert!(hears(more) && !hears(more), "the smaller name begins, and not twice in a row");
        assert!(!hears(less));

        // Nothing to tell: at the usual pace, and the larger name only when nobody comes.
        let newest = a.live().newest;
        for peer in [less, more] {
            a.talked(Near::Bluetooth, peer, Some(newest));
            ago(peer, 19);
            assert!(!hears(peer));
        }
        ago(more, 21);
        ago(less, 21);
        assert!(hears(more) && !hears(less));
        ago(less, 41);
        assert!(hears(less));

        // A letter does not wait, whoever has it. Failures slow it down to the usual pace.
        a.talked(Near::Bluetooth, less, Some(newest));
        a.send_text(1, "news").unwrap();
        assert!(!hears(less));
        ago(less, 5);
        assert!(hears(less));
        ago(less, 5);
        assert!(!hears(less));
        ago(less, 9);
        assert!(hears(less));
        // Somebody else's letter hurries just the same, or the haste would tell which one is ours.
        let newest = a.live().newest;
        a.talked(Near::Bluetooth, less, Some(newest));
        ago(less, 5);
        assert!(!hears(less));
        a.accept(
            vec![crate::offline::tests::garbage(1, 0)],
            true,
            &mut crate::errand::Room::default(),
        )
        .unwrap();
        assert!(hears(less));
        // A receipt that has waited its time is news as well.
        let newest = a.live().newest;
        a.talked(Near::Bluetooth, less, Some(newest));
        a.live().acks.insert(1);
        a.live().hush.insert(1, (Instant::now(), Instant::now() + Duration::from_secs(60)));
        ago(less, 5);
        assert!(!hears(less));
        a.live().hush.clear();
        assert!(hears(less));
        a.live().acks.clear();
        // In a crowd nobody makes more visits than with two neighbours.
        a.talked(Near::Bluetooth, less, Some(0));
        a.live().nearby = 6;
        ago(less, 11);
        assert!(!hears(less));
        ago(less, 13);
        assert!(hears(less));
        a.live().nearby = 2;
        ago(less, 9);
        // Wi-Fi hears them too: our failures over Bluetooth are not its concern.
        ago(less, 5);
        assert!(a.hears(Near::Lan, less) && !hears(less));
        // They answer, but break off before anything is confirmed: it is still a failure.
        a.talked(Near::Bluetooth, less, None);
        ago(less, 5);
        assert!(!hears(less));
        ago(less, 41);
        assert!(hears(less));
    }

    #[test]
    fn neighbours_are_counted_until_they_leave() {
        let (_dir, a, _b) = setup("count");
        a.set_offline(true).unwrap();
        a.hears(Near::Lan, [1; 8]);
        a.count_nearby();
        assert_eq!(a.status().nearby, 0, "heard, but the exchange may not work");
        a.talked(Near::Lan, [1; 8], None);
        a.talked(Near::Bluetooth, [1; 8], None);
        assert_eq!(a.status().nearby, 1, "one device by two ways");
        // Invented names do not push out those we have talked with.
        for i in 0..2 * NEIGHBOURS as u64 {
            a.hears(Near::Lan, (i + (9 << 56)).to_be_bytes());
        }
        assert!(a.live().near.len() <= NEIGHBOURS && a.live().near.contains_key(&[1; 8]));
        for n in a.live().near.values_mut() {
            n.stays = Some(Instant::now());
        }
        a.count_nearby();
        assert_eq!(a.status().nearby, 0);

        a.set_offline(false).unwrap();
        a.talked(Near::Lan, [1; 8], None);
        assert_eq!(a.status().nearby, 0, "the last conversation ended after the exchange was off");
    }

    #[test]
    fn the_name_does_not_last() {
        let (_dir, a, _b) = setup("name");
        let first = a.nearby_name().unwrap();
        assert_eq!(a.nearby_name().unwrap(), first);
        a.move_on();
        let second = a.nearby_name().unwrap();
        assert_ne!(second, first);
        a.live().name = Some((second, Instant::now(), now_ms() - NAME_LIVES.as_millis() as u64));
        assert_ne!(a.nearby_name().unwrap(), second);
    }
}
