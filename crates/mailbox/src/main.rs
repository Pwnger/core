//! The messenger's mailbox: a service on the Tor network that keeps other people's sealed envelopes in
//! memory. The secret is entered at start. The address and all links derive from it, so nothing is
//! written to disk.

use std::io::{IsTerminal, Write};
use std::process::ExitCode;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use msgr_net::crypto::{Key, expand, random};
use msgr_net::mailbox::Mailbox;
use msgr_net::net::{Journal, Net, State, Step, onion};
use msgr_net::pass::{Terms, issue};
use msgr_net::text::{decode_link, encode_link};
use msgr_net::tor::{Entries, Rules, Tor, state_dir};
use msgr_words::{Files, choose, closest, fill, system, tr};
use rustix::process::{Resource, Rlimit, setrlimit};
use tokio::signal::unix::{SignalKind, signal};
use zeroize::Zeroizing;

/// Languages other than English: docs/translation.md.
const PO: Files = include!(concat!(env!("OUT_DIR"), "/po.rs"));

type BoxError = Box<dyn std::error::Error + Send + Sync>;

const SECRET: &str = "msgrkey:1:";
const LINK: &str = "msgrbox:1:";
/// How much memory is given to messages unless told otherwise.
const MEMORY_MB: u32 = 512;
const QUOTA_MB: u32 = 50;
const LEAST_MB: u32 = 16;
const DAYS: u32 = 365;

fn help() -> &'static str {
    tr("\
pwnger-mailbox new                                a new mailbox secret: write it down
pwnger-mailbox link [--days 365] [--megabytes 50] a link for one owner and its QR code
pwnger-mailbox run [--megabytes 512]              keep the mailbox, all mail stays in memory
link and run ask for the secret or read it from the standard input.")
}

/// Everything derived from the secret.
struct Keys {
    /// The address of the service.
    address: Key,
    /// Passes and tickets are checked with it.
    passes: Key,
    /// Tor entry nodes are chosen from it.
    entries: Key,
}

impl Keys {
    fn new(secret: &str) -> Result<Self, BoxError> {
        let raw = decode_link(SECRET, secret)
            .ok()
            .filter(|raw| raw.len() == 32)
            .ok_or_else(|| tr("This is not a mailbox secret"))?;
        let key = |use_for: &[u8]| expand(&raw, &[b"msgr/v2/mailbox", use_for]);
        Ok(Self { address: key(b"address")?, passes: key(b"passes")?, entries: key(b"entries")? })
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    choose(PO, closest(PO, &system()));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match command(&args).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("! {e}");
            ExitCode::FAILURE
        }
    }
}

async fn command(args: &[&str]) -> Result<(), BoxError> {
    // A crash must not leave a memory dump with keys on the disk.
    setrlimit(Resource::Core, Rlimit { current: Some(0), maximum: Some(0) })?;
    match args {
        ["new"] => {
            let secret = Zeroizing::new(random::<32>()?.to_vec());
            println!("{}", *encode_link(SECRET, secret));
        }
        ["link", rest @ ..] => {
            let [days, megabytes] = options(rest, [("--days", DAYS), ("--megabytes", QUOTA_MB)])?;
            let link = link(&Keys::new(&secret()?)?, days, megabytes)?;
            println!("{}", *link);
            // Another program needs one line, while a person finds it easier to point a camera.
            if std::io::stdout().is_terminal() {
                println!("{}", picture(&link)?);
            }
        }
        ["run", rest @ ..] => {
            let [megabytes] = options(rest, [("--megabytes", MEMORY_MB)])?;
            enough(megabytes)?;
            run(Keys::new(&secret()?)?, megabytes).await?;
        }
        _ => println!("{}", help()),
    }
    Ok(())
}

/// Numbers after names. An unknown word is an error, not a silent default.
fn options<const N: usize>(args: &[&str], known: [(&str, u32); N]) -> Result<[u32; N], BoxError> {
    let mut out = known.map(|(_, value)| value);
    for pair in args.chunks(2) {
        let value = pair.get(1).and_then(|v| v.parse().ok()).filter(|v| *v > 0);
        let at = known.iter().position(|(name, _)| pair.first() == Some(name));
        match (at.and_then(|at| out.get_mut(at)), value) {
            (Some(place), Some(value)) => *place = value,
            _ => return Err(help().into()),
        }
    }
    Ok(out)
}

fn secret() -> Result<Zeroizing<String>, BoxError> {
    if std::io::stdin().is_terminal() {
        let prompt = tr("Mailbox secret: ");
        return Ok(Zeroizing::new(rpassword::prompt_password(prompt)?));
    }
    let mut line = Zeroizing::new(String::new());
    std::io::stdin().read_line(&mut line)?;
    Ok(line)
}

/// One queue may take a quarter of the room, and a file of 2 MiB has to fit into it.
fn enough(megabytes: u32) -> Result<(), BoxError> {
    if megabytes < LEAST_MB {
        return Err(tr("--megabytes: at least 16, otherwise files do not fit").into());
    }
    Ok(())
}

fn link(keys: &Keys, days: u32, megabytes: u32) -> Result<Zeroizing<String>, BoxError> {
    enough(megabytes)?;
    let today = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs() / 86_400;
    let until = u32::try_from(today)?.saturating_add(days);
    // A random number: we keep no list of issued links.
    let terms = Terms { until, megabytes, serial: u64::from_be_bytes(random()?) };
    let pass = Zeroizing::new(issue(&keys.passes, terms)?);
    let raw = [&onion(&keys.address)[..], &pass[..]].concat();
    Ok(encode_link(LINK, Zeroizing::new(raw)))
}

fn picture(link: &str) -> Result<String, BoxError> {
    use qrcode::render::unicode::Dense1x2;
    let code = qrcode::QrCode::with_error_correction_level(link, qrcode::EcLevel::L);
    let code = code.map_err(|e| e.to_string())?;
    // On a dark terminal the dots are light: swap the colors so that a camera can read the code.
    let draw = &mut code.render::<Dense1x2>();
    Ok(draw.dark_color(Dense1x2::Light).light_color(Dense1x2::Dark).build())
}

async fn run(keys: Keys, megabytes: u32) -> Result<(), BoxError> {
    let max = usize::try_from(u64::from(megabytes) << 20)?;
    let mailbox = Mailbox::new(keys.passes.clone(), max);
    let net = match Net::lab() {
        Some(net) => net,
        None => {
            let place = state_dir()
                .ok_or_else(|| tr("the folder for temporary files cannot be written to"))?;
            let rules = (Rules::default(), Entries::default());
            Net::Tor(Tor::new(Some(place), keys.entries.clone(), rules.0, rules.1))
        }
    };
    // Exit on the system's request: Tor state is in our memory.
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    tokio::select! {
        () = net.run() => {}
        () = mailbox.serve(&net, &keys.address) => {}
        () = report(&net, &mailbox) => {}
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    Ok(())
}

/// The steps in between are not worth a line.
fn said(state: State) -> Option<&'static str> {
    match state {
        State::Ready => Some(tr("online through Tor")),
        State::Offline => Some(tr("there is no internet, waiting for it")),
        State::Blocked => Some(tr("cannot reach Tor, trying again")),
        _ => None,
    }
}

/// What stands in the way of Tor in the latest try, if the one who keeps the mailbox can do something about it.
fn why(journal: &Journal) -> Option<&'static str> {
    let latest = journal.iter().rev().map(|(_, step)| step);
    let began = |step: &&Step| matches!(step, Step::Search(_) | Step::BuiltIn | Step::Ready);
    latest.take_while(|step| !began(step)).find_map(|step| match step {
        Step::Clock => Some(tr("the clock is wrong: set the right date, time and time zone")),
        Step::Filtered => Some(tr("something on the way does not let Tor through")),
        _ => None,
    })
}

/// Whoever reads the journal may have gone or stopped reading, and the mailbox works on: the lines go through a thread of
/// their own, and those that do not fit are dropped.
fn say(words: &str) {
    static JOURNAL: LazyLock<SyncSender<String>> = LazyLock::new(|| {
        let (say, lines) = sync_channel::<String>(64);
        std::thread::spawn(move || {
            for line in lines {
                let _ = writeln!(std::io::stdout(), "{line}");
            }
        });
        say
    });
    let _ = JOURNAL.try_send(words.to_owned());
}

/// Reports the connection when it changes, and once an hour how much is taken. No addresses, no numbers.
async fn report(net: &Net, mailbox: &Arc<Mailbox>) {
    let mut state = net.state();
    let (mut before, mut told) = (State::Off, None);
    let mut hourly = tokio::time::interval(Duration::from_secs(3600));
    // The first tick comes at once, when there is nothing to count yet.
    hourly.tick().await;
    loop {
        let now = *state.borrow_and_update();
        if let Some(words) = said(now).filter(|_| now != before) {
            (before, told) = (now, None);
            say(words);
        }
        // A later try may find out more than the first one.
        if now == State::Blocked
            && let Some(reason) = why(&net.journal().borrow()).filter(|r| told != Some(*r))
        {
            told = Some(reason);
            say(reason);
        }
        tokio::select! {
            changed = state.changed() => if changed.is_err() { return },
            _ = hourly.tick() => {
                let (bytes, owners) = mailbox.load();
                let words = tr("used: {size} MB, owners with mail: {owners}");
                let (size, owners) = (format!("{:.1}", bytes as f64 / 1e6), owners.to_string());
                say(&fill(words, &[("size", &size), ("owners", &owners)]));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A usual terminal is 80 columns: a wider code would wrap, and a camera could not read it.
    #[test]
    fn the_code_fits_a_terminal() -> Result<(), BoxError> {
        let secret = encode_link(SECRET, Zeroizing::new(vec![7; 32]));
        let drawn = picture(&link(&Keys::new(&secret)?, DAYS, QUOTA_MB)?)?;
        assert!(link(&Keys::new(&secret)?, DAYS, LEAST_MB - 1).is_err());
        assert!(enough(LEAST_MB - 1).is_err() && enough(LEAST_MB).is_ok());
        let widths: Vec<usize> = drawn.lines().map(|l| l.chars().count()).collect();
        assert!(widths.iter().all(|w| *w <= 80 && Some(w) == widths.first()), "{widths:?}");
        Ok(())
    }

    #[test]
    fn only_what_matters_is_said() {
        let all = [State::Ready, State::Offline, State::Blocked].map(said);
        assert!(all.iter().all(Option::is_some) && said(State::Off).is_none());
    }

    #[test]
    fn the_reason_is_of_the_latest_try() {
        let journal = |steps: &[Step]| steps.iter().map(|s| (UNIX_EPOCH, s.clone())).collect();
        let (search, clock) = (Step::Search(0), Step::Clock);
        assert!(why(&journal(&[search.clone(), clock.clone(), Step::Failed])).is_some());
        for next in [search.clone(), Step::BuiltIn, Step::Ready] {
            assert!(why(&journal(&[search.clone(), clock.clone(), next, Step::Lost])).is_none());
        }
    }
}
