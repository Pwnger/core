//! The network as the client sees it: connect to an onion address and accept connections to one's own.

use std::collections::VecDeque;
use std::io;
use std::sync::Arc;
use std::time::{Instant, SystemTime};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{mpsc, watch};

use crate::crypto::Key;
use crate::tor::{Entries, Rules, Tor};

/// The public key of a service: it is also its address.
pub type Onion = [u8; 32];

pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}
pub type Stream = Box<dyn Duplex>;

/// Whose connection this is: streams of one person share a circuit, of different persons never. Otherwise a mailbox that
/// sees in one circuit the pass of its host and a ticket to someone else's box would learn that the two know each other.
/// `None` means nobody's, that is how errands of others go.
pub type Whose = Option<u32>;

/// Incoming streams of a service. The service works while the receiver is alive.
pub type Incoming = mpsc::Receiver<Stream>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Off,
    /// Readiness in percent.
    Starting(u8),
    Ready,
    /// The Tor network cannot be reached. The attempts go on.
    Blocked,
    /// The device has no network at all. Nothing is tried until one appears.
    Offline,
}

/// What happened with the network. The journal is shown on the screen, so it has no addresses and keys.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// Looking for a way: through this many bridges, 0 means directly.
    Search(usize),
    /// The person's own ways did not work: through the bridges that came with the program.
    BuiltIn,
    /// The percentage and the words of `arti` itself, in English.
    Progress(u8, String),
    Ready,
    /// This way did not work.
    Failed,
    /// The network worked and went silent.
    Silent,
    /// The device slept, or nobody finds our services.
    Lost,
    /// Another network: the Wi-Fi changed or mobile data came on.
    Moved,
    /// The person changed the settings or pressed "Reconnect".
    Asked,
    /// The program that disguises bridges did not start or closed.
    NoDisguise,
    Offline,
    /// Connections open, but the other side does not speak Tor: a sign-in page of a hotel looks the same.
    Filtered,
    /// Tor refuses to work with a wrong clock.
    Clock,
}

impl Step {
    /// For a person, in English: the same rule as for errors.
    pub fn text(&self) -> &str {
        match self {
            Self::Search(0) => "Looking for a way into Tor directly",
            Self::Search(_) => "Looking for a way into Tor through bridges",
            Self::BuiltIn => "Looking for a way into Tor through built-in bridges",
            Self::Progress(_, words) => words,
            Self::Ready => "Online",
            Self::Failed => "This way did not work",
            Self::Silent => "The network went silent",
            Self::Lost => "The connection was lost",
            Self::Moved => "The network has changed",
            Self::Asked => "Starting over at your request",
            Self::NoDisguise => "The program for bridges does not work",
            Self::Offline => "There is no internet, waiting for it",
            Self::Filtered => "Something is blocking Tor: sign in to this Wi-Fi or add bridges",
            Self::Clock => "The clock is wrong: set the right date, time and time zone",
        }
    }

    /// The same stage of loading, only the numbers differ: one line is enough for it.
    fn continues(&self, last: &Self) -> bool {
        let words = |s: &str| s.split(|c: char| c.is_ascii_digit()).collect::<String>();
        match (self, last) {
            (Self::Progress(_, a), Self::Progress(_, b)) => words(a) == words(b),
            (Self::Offline | Self::Filtered | Self::Clock, _) => self == last,
            _ => false,
        }
    }
}

/// From old to new.
pub type Journal = VecDeque<(SystemTime, Step)>;

pub(crate) fn note(journal: &watch::Sender<Journal>, step: Step) {
    const MOST: usize = 200;
    journal.send_modify(|all| {
        if all.back().is_some_and(|(_, last)| step.continues(last)) {
            all.pop_back();
        } else if all.len() == MOST {
            all.pop_front();
        }
        all.push_back((SystemTime::now(), step));
    });
}

#[derive(Clone)]
pub enum Net {
    Tor(Arc<Tor>),
    #[cfg(any(test, feature = "testnet"))]
    Local(Arc<crate::local::Local>),
}

impl Net {
    /// The test network from the `MSGR_LAB` directory. Released programs do not have it: only tests turn on the `testnet`
    /// feature.
    pub fn lab() -> Option<Self> {
        #[cfg(any(test, feature = "testnet"))]
        if let Some(dir) = std::env::var_os("MSGR_LAB") {
            return Some(Self::Local(crate::local::Local::new(dir.into())));
        }
        None
    }

    /// Keeps the network until the future is cancelled: the keys and the state disappear with it.
    pub async fn run(&self) {
        match self {
            Self::Tor(tor) => tor.run().await,
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(local) => local.run().await,
        }
    }

    pub async fn dial(&self, to: &Onion, whose: Whose) -> io::Result<Stream> {
        match self {
            Self::Tor(tor) => tor.dial(to, whose).await,
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(local) => local.dial(to).await,
        }
    }

    /// The test network has a list of languages of its own, with small files.
    pub fn languages(&self) -> Option<String> {
        match self {
            Self::Tor(_) => None,
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(_) => Some(crate::local::languages()),
        }
    }

    /// A safe connection to an ordinary site, from a place that nobody can tie to our other ones, or `direct`, past Tor.
    pub(crate) async fn site(&self, host: &str, direct: bool) -> io::Result<Stream> {
        match self {
            Self::Tor(_) if direct => crate::tor::straight(host).await,
            Self::Tor(tor) => tor.site(host).await,
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(local) => local.site(direct),
        }
    }

    /// A question asked at `asked` was never answered: next time go to this contact another way.
    pub fn forget(&self, who: u32, to: &Onion, asked: Instant) {
        match self {
            Self::Tor(tor) => tor.forget(who, to, asked),
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(_) => {}
        }
    }

    /// Brings up a service with this key as soon as the network is ready.
    pub fn listen(&self, secret: &Key) -> Incoming {
        match self {
            Self::Tor(tor) => tor.listen(secret),
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(local) => local.listen(secret),
        }
    }

    /// Bridges and countries. The test network does not know them.
    pub fn set_rules(&self, rules: Rules) {
        match self {
            Self::Tor(tor) => tor.set_rules(rules),
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(_) => {}
        }
    }

    /// Builds the connection anew, as after a start.
    pub fn restart(&self) {
        match self {
            Self::Tor(tor) => tor.restart(),
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(local) => local.restart(),
        }
    }

    /// The person is here: the next try to enter the network need not wait.
    pub fn hasten(&self) {
        match self {
            Self::Tor(tor) => tor.hasten(),
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(_) => {}
        }
    }

    pub fn journal(&self) -> watch::Receiver<Journal> {
        match self {
            Self::Tor(tor) => tor.journal(),
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(local) => local.journal(),
        }
    }

    /// Entry nodes worth remembering. The test network does not choose them.
    pub fn entries(&self) -> Option<watch::Receiver<Entries>> {
        match self {
            Self::Tor(tor) => Some(tor.entries()),
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(_) => None,
        }
    }

    pub fn state(&self) -> watch::Receiver<State> {
        match self {
            Self::Tor(tor) => tor.state(),
            #[cfg(any(test, feature = "testnet"))]
            Self::Local(local) => local.state(),
        }
    }
}

/// The address of the service with this key.
pub fn onion(secret: &Key) -> Onion {
    tor_llcrypto::pk::ed25519::Keypair::from_bytes(secret).verifying_key().to_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn journal_joins_progress_and_forgets_the_oldest() {
        let journal = watch::Sender::default();
        let said = |n| Step::Progress(n, format!("{n}%: fetching microdescriptors ({n}/9)"));
        for step in [Step::Search(2), said(1), said(2), Step::Progress(3, "3%: other".into())] {
            note(&journal, step);
        }
        let steps = |j: &watch::Sender<Journal>| -> Vec<Step> {
            j.borrow().iter().map(|(_, step)| step.clone()).collect()
        };
        let other = Step::Progress(3, "3%: other".into());
        assert_eq!(steps(&journal), [Step::Search(2), said(2), other]);
        for step in [Step::Offline, Step::Offline, Step::Clock] {
            note(&journal, step);
        }
        assert_eq!(steps(&journal)[3..], [Step::Offline, Step::Clock]);
        (0..300).for_each(|_| note(&journal, Step::Ready));
        assert_eq!(steps(&journal), vec![Step::Ready; 200]);
        // A full journal continues the last line and does not lose the first.
        note(&journal, said(1));
        note(&journal, said(2));
        assert_eq!(steps(&journal).iter().filter(|s| **s == Step::Ready).count(), 199);
        assert_eq!(steps(&journal).last(), Some(&said(2)));
    }
}
