//! §5: Triple Ratchet (Signal, Double Ratchet rev. 4). The post-quantum half is an SCKA where the ML-KEM-1024 key or ciphertext
//! travels whole in every message. A security review should look at it closely.

use msgr_net::crypto::{
    Bytes, CT, Digest, EK, EcSecret, KemSecret, Key, Point, Shared, TAG, ZERO_NONCE, encapsulate,
    expand, h384, hkdf, hmac384, open, seal,
};
use msgr_net::wire::{Reader, pad};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::content::CONTENT;
use crate::envelope::{PLAIN, Salt};
use crate::{Error, Result};

const HEADER: usize = PLAIN - CONTENT - TAG;
/// How many numbers may be skipped. The limit is large, otherwise a long loss of connection would kill the session for good;
/// 65,536 HKDF steps take a fraction of a second.
const MAX_SKIP: u32 = 65_536;
/// How many skipped keys we remember. An older message comes again as a resend (§9).
const KEEP: u32 = 1024;
/// How many past epochs we remember. In a live conversation a new one starts every second or two, while a letter on a network
/// with three relays and a service lookup may be half a minute late.
const EPOCHS: u32 = 32;

/// A P-384 private key in the form in which it lies in the database.
type Scalar = Zeroizing<Vec<u8>>;

#[derive(Clone, Serialize, Deserialize)]
struct Chain {
    key: Key,
    n: u32,
}

impl Chain {
    fn new(key: Key) -> Self {
        Self { key, n: 0 }
    }

    fn step_ec(&mut self) -> Result<Key> {
        let step = |tag: u8| -> Result<Key> {
            let out = hmac384(&self.key[..], &[tag]);
            out.first_chunk().map(|k| Zeroizing::new(*k)).ok_or(Error::Crypto)
        };
        let (mk, next) = (step(1)?, step(2)?);
        self.key = next;
        self.n = self.n.checked_add(1).ok_or(Error::Limit)?;
        Ok(mk)
    }

    fn step_pq(&mut self) -> Result<Key> {
        let okm = expand::<64>(&self.key[..], &[b"msgr/v1/pq/ck", &self.n.to_be_bytes()])?;
        let (next, mk) = halves(&okm)?;
        self.key = next;
        self.n = self.n.checked_add(1).ok_or(Error::Limit)?;
        Ok(mk)
    }
}

fn halves(okm: &[u8; 64]) -> Result<(Key, Key)> {
    let (a, b) = okm.split_at_checked(32).ok_or(Error::Crypto)?;
    let key = |s: &[u8]| s.try_into().map(Zeroizing::new).map_err(|_| Error::Crypto);
    Ok((key(a)?, key(b)?))
}

#[derive(Clone, Serialize, Deserialize)]
struct Skipped {
    dh: Point,
    n: u32,
    /// In a box: a list that grows or loses an item copies what is in it and does not wipe the old place.
    key: Box<Key>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Epoch {
    epoch: u32,
    send: Chain,
    recv: Chain,
    skipped: Vec<(u32, Box<Key>)>,
}

#[derive(Clone, Serialize, Deserialize)]
enum Scka {
    /// We start epoch `epoch + 1`: we send the key until the ciphertext comes.
    SendKey { dk: Zeroizing<Vec<u8>>, ek: Vec<u8> },
    /// We answered in epoch `epoch`: we send the ciphertext until the other side shows that epoch.
    SendCt { ct: Vec<u8> },
    /// The other side starts the next epoch.
    Wait,
}

impl Scka {
    fn start() -> Result<Self> {
        let k = KemSecret::generate()?;
        Ok(Self::SendKey { dk: Zeroizing::new(k.secret_bytes().to_vec()), ek: k.public().to_vec() })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Ratchet {
    ad: Digest,
    /// The invitee speaks first: in Signal's terms this is Alice.
    alice: bool,
    dh_self: Scalar,
    dh_peer: Option<Point>,
    root: Key,
    send: Option<Chain>,
    recv: Option<Chain>,
    prev_n: u32,
    skipped: Vec<Skipped>,
    pq_root: Key,
    /// In boxes for the same reason as `Skipped::key`.
    #[allow(clippy::vec_box)]
    epochs: Vec<Box<Epoch>>,
    scka: Scka,
}

struct Header {
    dh: Point,
    pn: u32,
    n: u32,
    epoch: u32,
    pq_n: u32,
    kind: u8,
    scka_epoch: u32,
    data: Vec<u8>,
}

impl Header {
    fn encode(&self) -> Result<Vec<u8>> {
        let mut out = vec![1];
        out.extend_from_slice(&self.dh[..]);
        for v in [self.pn, self.n, self.epoch, self.pq_n] {
            out.extend_from_slice(&v.to_be_bytes());
        }
        out.push(self.kind);
        out.extend_from_slice(&self.scka_epoch.to_be_bytes());
        out.extend_from_slice(&self.data);
        pad(out, HEADER)
    }

    fn decode(raw: &[u8]) -> Result<Self> {
        let mut r = Reader::new(raw);
        if r.u8()? != 1 {
            return Err(Error::Format);
        }
        let mut h = Self {
            dh: Bytes(r.array()?),
            pn: r.u32()?,
            n: r.u32()?,
            epoch: r.u32()?,
            pq_n: r.u32()?,
            kind: r.u8()?,
            scka_epoch: r.u32()?,
            data: Vec::new(),
        };
        let len = match h.kind {
            0 => 0,
            1 => EK,
            2 => CT,
            _ => return Err(Error::Format),
        };
        h.data = r.take(len)?.to_vec();
        Ok(h)
    }
}

fn root_step(root: &Key, dh: &Shared) -> Result<(Key, Key)> {
    halves(&*hkdf::<64>(&root[..], &dh[..], &[b"msgr/v1/dr/rk"])?)
}

/// The envelope salt goes into the key: if the database is rolled back and a number repeats, the key is still new.
fn message_key(ec: &Key, pq: &Key, salt: &Salt) -> Result<Key> {
    let ikm = Zeroizing::new([&ec[..], salt].concat());
    hkdf(&pq[..], &ikm, &[b"msgr/v1/hybrid"])
}

fn dh(secret: &Scalar, peer: &Point) -> Result<Shared> {
    EcSecret::from_bytes(secret)?.agree(peer)
}

fn new_dh() -> Result<Scalar> {
    Ok(Zeroizing::new(EcSecret::generate()?.as_bytes().to_vec()))
}

impl Ratchet {
    fn new(sk: &Key, ad: Digest, alice: bool, dh_self: Scalar) -> Result<Self> {
        let (root, pq_root) = halves(&*expand::<64>(&sk[..], &[b"msgr/v1/ratchet"])?)?;
        let mut state = Self {
            ad,
            alice,
            dh_self,
            dh_peer: None,
            root,
            send: None,
            recv: None,
            prev_n: 0,
            skipped: Vec::new(),
            pq_root,
            epochs: Vec::new(),
            scka: if alice { Scka::start()? } else { Scka::Wait },
        };
        state.add_epoch(0, &Zeroizing::new([0; 32]))?;
        Ok(state)
    }

    /// The invitee: knows the inviter's ratchet key and writes first.
    pub fn alice(sk: &Key, ad: Digest, peer: Point) -> Result<Self> {
        let mut s = Self::new(sk, ad, true, new_dh()?)?;
        let (root, ck) = root_step(&s.root, &dh(&s.dh_self, &peer)?)?;
        (s.root, s.send, s.dh_peer) = (root, Some(Chain::new(ck)), Some(peer));
        Ok(s)
    }

    /// The inviter: can write only after the first message from the other side.
    pub fn bob(sk: &Key, ad: Digest, own: &EcSecret) -> Result<Self> {
        Self::new(sk, ad, false, Zeroizing::new(own.as_bytes().to_vec()))
    }

    pub fn can_send(&self) -> bool {
        self.send.is_some()
    }

    fn epoch(&self) -> u32 {
        self.epochs.last().map_or(0, |e| e.epoch)
    }

    fn next_epoch(&self) -> Result<u32> {
        self.epoch().checked_add(1).ok_or(Error::Limit)
    }

    fn add_epoch(&mut self, epoch: u32, secret: &Key) -> Result<()> {
        let info = epoch.to_be_bytes();
        let okm = hkdf::<96>(&self.pq_root[..], &secret[..], &[b"msgr/v1/pq/rk", &info])?;
        let mut r = Reader::new(&okm[..]);
        let mut next = || r.array().map(Zeroizing::new);
        let (root, a2b, b2a) = (next()?, next()?, next()?);
        let (send, recv) = if self.alice { (a2b, b2a) } else { (b2a, a2b) };
        self.pq_root = root;
        self.epochs.push(Box::new(Epoch {
            epoch,
            send: Chain::new(send),
            recv: Chain::new(recv),
            skipped: Vec::new(),
        }));
        // A later one comes again as a resend, encrypted anew (§9).
        self.epochs.retain(|e| epoch.saturating_sub(e.epoch) < EPOCHS);
        Ok(())
    }

    /// Encrypts the content into the plaintext of an envelope. On error the state stays as it was.
    pub fn encrypt(&mut self, content: &[u8], salt: &Salt) -> Result<Vec<u8>> {
        if content.len() != CONTENT {
            return Err(Error::Format);
        }
        let mut s = self.clone();
        let (n, ec) = {
            let chain = s.send.as_mut().ok_or(Error::Crypto)?;
            (chain.n, chain.step_ec()?)
        };
        let next = s.next_epoch()?;
        let last = s.epochs.last_mut().ok_or(Error::Crypto)?;
        let (epoch, pq_n, pq) = (last.epoch, last.send.n, last.send.step_pq()?);
        let (kind, scka_epoch, data) = match &s.scka {
            Scka::SendKey { ek, .. } => (1, next, ek.clone()),
            Scka::SendCt { ct } => (2, epoch, ct.clone()),
            Scka::Wait => (0, 0, Vec::new()),
        };
        let header = Header {
            dh: EcSecret::from_bytes(&s.dh_self)?.public()?,
            pn: s.prev_n,
            n,
            epoch,
            pq_n,
            kind,
            scka_epoch,
            data,
        }
        .encode()?;
        let ct =
            seal(&*message_key(&ec, &pq, salt)?, ZERO_NONCE, &s.aad(&header), content.to_vec())?;
        *self = s;
        Ok([header, ct].concat())
    }

    /// The state changes only after the AEAD check succeeds.
    pub fn decrypt(&mut self, plain: &[u8], salt: &Salt) -> Result<Zeroizing<Vec<u8>>> {
        if plain.len() != PLAIN {
            return Err(Error::Format);
        }
        let (raw, ct) = plain.split_at_checked(HEADER).ok_or(Error::Format)?;
        let h = Header::decode(raw)?;
        let mut s = self.clone();
        s.receive_ct(&h)?;
        let key = message_key(&s.receive_ec(&h)?, &s.receive_pq(&h)?, salt)?;
        let content = Zeroizing::new(open(&key, ZERO_NONCE, &s.aad(raw), ct)?);
        s.advance_scka(&h)?;
        *self = s;
        Ok(content)
    }

    fn aad(&self, header: &[u8]) -> Vec<u8> {
        [b"msgr/v1/msg", &self.ad[..], header].concat()
    }

    fn receive_ct(&mut self, h: &Header) -> Result<()> {
        if h.kind != 2 || h.scka_epoch <= self.epoch() {
            return Ok(());
        }
        let Scka::SendKey { dk, .. } = &self.scka else {
            return Err(Error::Format);
        };
        if h.scka_epoch != self.next_epoch()? {
            return Err(Error::Format);
        }
        let ss = KemSecret::from_parts(dk.to_vec(), Vec::new()).decapsulate(&h.data)?;
        self.add_epoch(h.scka_epoch, &ss)?;
        self.scka = Scka::Wait;
        Ok(())
    }

    fn advance_scka(&mut self, h: &Header) -> Result<()> {
        let epoch = self.epoch();
        if matches!(self.scka, Scka::SendCt { .. }) && h.epoch == epoch {
            self.scka = Scka::start()?;
        } else if h.kind == 1 && h.scka_epoch > epoch {
            let next = self.next_epoch()?;
            if h.scka_epoch != next || !matches!(self.scka, Scka::Wait) {
                return Err(Error::Format);
            }
            let (ct, ss) = encapsulate(&h.data)?;
            self.add_epoch(next, &ss)?;
            self.scka = Scka::SendCt { ct };
        }
        Ok(())
    }

    fn receive_pq(&mut self, h: &Header) -> Result<Key> {
        if h.epoch > self.epoch() {
            return Err(Error::Format);
        }
        let e = self.epochs.iter_mut().find(|e| e.epoch == h.epoch).ok_or(Error::Replay)?;
        if h.pq_n < e.recv.n {
            let at = e.skipped.iter().position(|(n, _)| *n == h.pq_n).ok_or(Error::Replay)?;
            return Ok(Key::clone(&e.skipped.remove(at).1));
        }
        if h.pq_n - e.recv.n > MAX_SKIP {
            return Err(Error::Limit);
        }
        while e.recv.n < h.pq_n {
            let n = e.recv.n;
            let key = e.recv.step_pq()?;
            if h.pq_n - n <= KEEP {
                e.skipped.push((n, Box::new(key)));
            }
        }
        let key = e.recv.step_pq()?;
        // In all epochs together, the oldest go first.
        let all: usize = self.epochs.iter().map(|e| e.skipped.len()).sum();
        let mut extra = all.saturating_sub(KEEP as usize);
        for e in &mut self.epochs {
            let some = extra.min(e.skipped.len());
            e.skipped.drain(..some);
            extra -= some;
        }
        Ok(key)
    }

    fn receive_ec(&mut self, h: &Header) -> Result<Key> {
        if let Some(at) = self.skipped.iter().position(|k| k.dh == h.dh && k.n == h.n) {
            // Moved out of its box, it would leave the old place unwiped.
            return Ok(Key::clone(&self.skipped.remove(at).key));
        }
        if self.dh_peer != Some(h.dh) || self.recv.is_none() {
            self.skip_ec(h.pn)?;
            self.dh_step(h.dh)?;
        }
        self.skip_ec(h.n)?;
        let chain = self.recv.as_mut().ok_or(Error::Crypto)?;
        if chain.n != h.n {
            return Err(Error::Replay);
        }
        chain.step_ec()
    }

    fn skip_ec(&mut self, until: u32) -> Result<()> {
        let (Some(chain), Some(dh)) = (self.recv.as_mut(), self.dh_peer) else {
            return Ok(());
        };
        if until.saturating_sub(chain.n) > MAX_SKIP {
            return Err(Error::Limit);
        }
        while chain.n < until {
            let n = chain.n;
            let key = chain.step_ec()?;
            if until - n <= KEEP {
                self.skipped.push(Skipped { dh, n, key: Box::new(key) });
            }
        }
        let extra = self.skipped.len().saturating_sub(KEEP as usize);
        self.skipped.drain(..extra);
        Ok(())
    }

    fn dh_step(&mut self, peer: Point) -> Result<()> {
        self.prev_n = self.send.as_ref().map_or(0, |c| c.n);
        let (root, recv) = root_step(&self.root, &dh(&self.dh_self, &peer)?)?;
        self.dh_self = new_dh()?;
        let (root, send) = root_step(&root, &dh(&self.dh_self, &peer)?)?;
        self.root = root;
        self.recv = Some(Chain::new(recv));
        self.send = Some(Chain::new(send));
        self.dh_peer = Some(peer);
        Ok(())
    }
}

pub fn associated_data(transcript: &[u8; 64]) -> Digest {
    h384(&[transcript])
}

#[cfg(test)]
mod tests {
    use super::*;

    const SALT: Salt = [3; 24];

    fn pair() -> (Ratchet, Ratchet) {
        let sk = Zeroizing::new([7; 32]);
        let own = EcSecret::generate().unwrap();
        let a = Ratchet::alice(&sk, Bytes([1; 48]), own.public().unwrap()).unwrap();
        (a, Ratchet::bob(&sk, Bytes([1; 48]), &own).unwrap())
    }

    fn msg(tag: u32) -> Vec<u8> {
        pad(tag.to_be_bytes().to_vec(), CONTENT).unwrap()
    }

    /// When there is no room for skipped keys, the oldest are forgotten, not the newest.
    #[test]
    fn oldest_skipped_keys_go_first() {
        let (mut a, mut b) = pair();
        let sent: Vec<_> = (0..KEEP + 4).map(|i| a.encrypt(&msg(i), &SALT).unwrap()).collect();
        for i in [KEEP, 0, KEEP + 3, KEEP - 1, 3] {
            assert_eq!(*b.decrypt(&sent[i as usize], &SALT).unwrap(), msg(i), "{i}");
        }
        assert!(b.decrypt(&sent[1], &SALT).is_err());
    }

    /// The limit is for all epochs together, and the oldest of them pays.
    #[test]
    fn skipped_keys_have_one_limit_for_all_epochs() {
        let (mut a, mut b) = pair();
        let mut late = Vec::new();
        for round in 0..3 {
            for i in 0..KEEP / 2 {
                late.push(a.encrypt(&msg(i), &SALT).unwrap());
            }
            b.decrypt(&a.encrypt(&msg(round), &SALT).unwrap(), &SALT).unwrap();
            let start = b.epoch();
            while b.epoch() < start + 2 {
                a.decrypt(&b.encrypt(&msg(2), &SALT).unwrap(), &SALT).unwrap();
                b.decrypt(&a.encrypt(&msg(3), &SALT).unwrap(), &SALT).unwrap();
            }
        }
        let all: usize = b.epochs.iter().map(|e| e.skipped.len()).sum();
        assert!(all <= KEEP as usize, "{all}");
        assert!(b.decrypt(&late[0], &SALT).is_err());
        assert_eq!(*b.decrypt(late.last().unwrap(), &SALT).unwrap(), msg(KEEP / 2 - 1));
    }

    #[test]
    fn dialogue_advances_both_ratchets() {
        let (mut a, mut b) = pair();
        assert!(!b.can_send());
        for i in 0..40 {
            let m = a.encrypt(&msg(i), &SALT).unwrap();
            assert_eq!(*b.decrypt(&m, &SALT).unwrap(), msg(i));
            let m = b.encrypt(&msg(i + 1000), &SALT).unwrap();
            assert_eq!(*a.decrypt(&m, &SALT).unwrap(), msg(i + 1000));
        }
        assert!(a.epoch() >= 19 && b.epoch() >= 19, "{} {}", a.epoch(), b.epoch());
        assert!(a.epochs.len() <= EPOCHS as usize && a.skipped.is_empty());
    }

    #[test]
    fn replay_tamper_and_foreign_key() {
        let (mut a, mut b) = pair();
        let m = a.encrypt(&msg(1), &SALT).unwrap();
        for i in [0, 1, 50, 100, 110, 118, 1700, PLAIN - 1] {
            let mut bad = m.clone();
            bad[i] ^= 1;
            assert!(b.decrypt(&bad, &SALT).is_err(), "byte {i}");
        }
        assert!(b.decrypt(&m[..PLAIN - 1], &SALT).is_err());
        assert!(pair().1.decrypt(&m, &SALT).is_err());
        assert!(b.decrypt(&m, &[0; 24]).is_err(), "wrong salt");
        b.decrypt(&m, &SALT).expect("spoiled copies must not have moved the state");
        assert_eq!(b.decrypt(&m, &SALT).unwrap_err(), Error::Replay);
    }

    /// A letter got stuck on the way while the conversation went on.
    #[test]
    fn a_letter_may_be_late_by_many_epochs() {
        let (mut a, mut b) = pair();
        b.decrypt(&a.encrypt(&msg(0), &SALT).unwrap(), &SALT).unwrap();
        let late = a.encrypt(&msg(1), &SALT).unwrap();
        let start = b.epoch();
        let mut talk = |until: u32| {
            while b.epoch() < until {
                a.decrypt(&b.encrypt(&msg(2), &SALT).unwrap(), &SALT).unwrap();
                b.decrypt(&a.encrypt(&msg(3), &SALT).unwrap(), &SALT).unwrap();
            }
            b.clone().decrypt(&late, &SALT)
        };
        assert_eq!(*talk(start + EPOCHS - 2).unwrap(), msg(1));
        assert_eq!(talk(start + EPOCHS).unwrap_err(), Error::Replay);
    }

    /// Random losses, reordering and repeats: everything that arrived for the first time must decrypt, and the sides must not
    /// diverge.
    #[test]
    fn random_loss_and_reordering() {
        let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
        let mut rnd = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut a, mut b) = pair();
        b.decrypt(&a.encrypt(&msg(0), &SALT).unwrap(), &SALT).unwrap();
        let (mut to_a, mut to_b) = (Vec::new(), Vec::new());
        let mut got = 0;
        for i in 1..4000 {
            let (me, out) = if rnd(2) == 0 { (&mut a, &mut to_b) } else { (&mut b, &mut to_a) };
            // Without a limit the queue would grow, and the test would check only lateness.
            if rnd(10) > 0 && out.len() < 6 {
                out.push((i, me.encrypt(&msg(i), &SALT).unwrap()));
            }
            let (me, inbox) = if rnd(2) == 0 { (&mut a, &mut to_a) } else { (&mut b, &mut to_b) };
            if !inbox.is_empty() && rnd(3) > 0 {
                let at = rnd(inbox.len().min(4) as u64) as usize;
                let (tag, m) = inbox.remove(at);
                match me.decrypt(&m, &SALT) {
                    Ok(p) => {
                        assert_eq!(*p, msg(tag));
                        got += 1;
                        assert!(me.decrypt(&m, &SALT).is_err(), "a repeat was accepted");
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        }
        assert!(got > 1500, "{got}");
        to_a.clear();
        to_b.clear();
        for i in 0..4 {
            b.decrypt(&a.encrypt(&msg(i), &SALT).unwrap(), &SALT).unwrap();
            a.decrypt(&b.encrypt(&msg(i), &SALT).unwrap(), &SALT).unwrap();
        }
        assert!(a.epoch() > 100, "{}", a.epoch());
    }

    #[test]
    fn long_loss_does_not_kill_the_session() {
        let (mut a, mut b) = pair();
        b.decrypt(&a.encrypt(&msg(0), &SALT).unwrap(), &SALT).unwrap();
        let burn = |r: &mut Ratchet, n: u32| {
            for _ in 0..n {
                r.send.as_mut().unwrap().step_ec().unwrap();
                r.epochs.last_mut().unwrap().send.step_pq().unwrap();
            }
        };
        let early = a.encrypt(&msg(1), &SALT).unwrap();
        burn(&mut a, 5000);
        let late = a.encrypt(&msg(2), &SALT).unwrap();
        b.decrypt(&a.encrypt(&msg(3), &SALT).unwrap(), &SALT).unwrap();
        b.decrypt(&late, &SALT).unwrap();
        assert_eq!(b.decrypt(&early, &SALT).unwrap_err(), Error::Replay);
        assert!(b.skipped.len() <= KEEP as usize);
        burn(&mut a, MAX_SKIP + 1);
        assert_eq!(
            b.decrypt(&a.encrypt(&msg(4), &SALT).unwrap(), &SALT).unwrap_err(),
            Error::Limit
        );
    }

    #[test]
    fn state_survives_serialization() {
        let (mut a, mut b) = pair();
        b.decrypt(&a.encrypt(&msg(0), &SALT).unwrap(), &SALT).unwrap();
        let raw = postcard::to_allocvec(&b).unwrap();
        let mut b: Ratchet = postcard::from_bytes(&raw).unwrap();
        a.decrypt(&b.encrypt(&msg(5), &SALT).unwrap(), &SALT).unwrap();
    }
}
