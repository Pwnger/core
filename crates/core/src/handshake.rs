//! §4: the handshake by invitation. A new combination of known parts, so a security review should look at it closely.

use msgr_net::crypto::{
    Bytes, CT, EK, EcSecret, IDPK, KemSecret, Key, POINT, Point, SIG, Shared, ZERO_NONCE,
    encapsulate, h512, hkdf, open, same, seal, verify,
};
use msgr_net::wire::Reader;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::envelope::Queue;
use crate::identity::{Fingerprint, Identity, fingerprint};
use crate::ratchet::{Ratchet, associated_data};
use crate::{Error, Result};

const SIGNED: usize = 1 + 1 + 4 + IDPK + POINT + EK;
const PREKEY: usize = SIGNED + SIG;
const MAX_AGE: u32 = 8 * 86400;
pub(crate) const MAX_SKEW: u32 = 86400;

pub struct Session {
    pub peer: Fingerprint,
    pub ratchet: Ratchet,
    pub send: Queue,
    pub recv: Queue,
    /// By it the sides recognize each other when one of them is restored from a backup.
    pub renew: Key,
}

/// A one-time prekey with its secrets. Lives until the end of the handshake.
#[derive(Clone, Serialize, Deserialize)]
pub struct Prekey {
    x: Zeroizing<Vec<u8>>,
    dk: Zeroizing<Vec<u8>>,
    pub public: Vec<u8>,
}

impl Prekey {
    fn new(id: &Identity, role: u8, now: u32) -> Result<Self> {
        let x = EcSecret::generate()?;
        let kem = KemSecret::generate()?;
        let mut public =
            [&[1, role][..], &now.to_be_bytes(), id.public(), &x.public()?[..], kem.public()]
                .concat();
        let sig = id.sign("prekey", &public)?;
        public.extend_from_slice(&sig);
        Ok(Self {
            x: Zeroizing::new(x.as_bytes().to_vec()),
            dk: Zeroizing::new(kem.secret_bytes().to_vec()),
            public,
        })
    }

    pub fn inviter(id: &Identity, now: u32) -> Result<Self> {
        Self::new(id, 0, now)
    }

    /// Leaves only what the other side has seen.
    pub fn forget(&mut self) {
        (self.x, self.dk) = Default::default();
    }

    fn decapsulate(&self, ct: &[u8]) -> Result<Key> {
        KemSecret::from_parts(self.dk.to_vec(), Vec::new()).decapsulate(ct)
    }
}

struct Public<'a> {
    peer: Fingerprint,
    x: Point,
    ek: &'a [u8],
}

/// When step 1 was made, by the clock of its author. [`respond`] checks the signature under it.
pub fn begun(p_i: &[u8]) -> Result<u32> {
    let mut r = Reader::new(p_i);
    r.take(2)?;
    r.u32()
}

fn check_prekey(raw: &[u8], role: u8, now: u32) -> Result<Public<'_>> {
    if raw.len() != PREKEY {
        return Err(Error::Format);
    }
    let (signed, sig) = raw.split_at_checked(SIGNED).ok_or(Error::Format)?;
    let mut r = Reader::new(signed);
    if r.u8()? != 1 || r.u8()? != role {
        return Err(Error::Format);
    }
    let created = r.u32()?;
    if created > now.saturating_add(MAX_SKEW) || now > created.saturating_add(MAX_AGE) {
        return Err(Error::Crypto);
    }
    let public: [u8; IDPK] = r.array()?;
    verify(&public, "prekey", signed, sig)?;
    Ok(Public { peer: fingerprint(&public), x: Bytes(r.array()?), ek: r.rest() })
}

fn split<const N: usize, const M: usize>(okm: &[u8; M]) -> Result<[Key; N]> {
    let mut r = Reader::new(okm);
    let mut out: [Key; N] = std::array::from_fn(|_| Zeroizing::new([0; 32]));
    for k in &mut out {
        *k = Zeroizing::new(r.array()?);
    }
    Ok(out)
}

fn stage1(
    s: &Key,
    p_i: &[u8],
    ct1: &[u8],
    x_r: &Point,
    dh: &Shared,
    ss1: &Key,
) -> Result<([u8; 64], Key, Key)> {
    let t1 = h512(&[b"msgr/v1/hs1", p_i, ct1, &x_r[..]]);
    let ikm = Zeroizing::new([&dh[..], &ss1[..]].concat());
    let okm = hkdf::<64>(&s[..], &ikm, &[b"msgr/v1/hs/1", &t1])?;
    let [ck1, k1] = split(&okm)?;
    Ok((t1, ck1, k1))
}

struct Stage2 {
    t2: [u8; 64],
    sk: Key,
    k2: Key,
    /// From the invitee to the inviter and back.
    q_ri: Queue,
    q_ir: Queue,
    renew: Key,
}

fn stage2(ck1: &Key, t1: &[u8; 64], p_r: &[u8], ct2: &[u8], ss2: &Key) -> Result<Stage2> {
    let t2 = h512(&[b"msgr/v1/hs2", t1, p_r, ct2]);
    let okm = hkdf::<160>(&ck1[..], &ss2[..], &[b"msgr/v1/hs/2", &t2])?;
    let [sk, k2, ri, ir, renew] = split(&okm)?;
    Ok(Stage2 { t2, sk, k2, q_ri: Queue::new(ri), q_ir: Queue::new(ir), renew })
}

/// The state of the invitee between steps 2 and 3.
#[derive(Clone, Serialize, Deserialize)]
pub struct Pending {
    prekey: Prekey,
    ck1: Key,
    t1: Vec<u8>,
    peer: Fingerprint,
}

/// Step 2: the invitee checks the inviter's prekey and responds.
pub fn respond(
    id: &Identity,
    s: &Key,
    expected: &Fingerprint,
    p_i: &[u8],
    now: u32,
) -> Result<(Vec<u8>, Pending)> {
    let inviter = check_prekey(p_i, 0, now)?;
    if !same(&inviter.peer[..], &expected[..]) || inviter.peer == id.fingerprint() {
        return Err(Error::Crypto);
    }
    let prekey = Prekey::new(id, 1, now)?;
    let x = EcSecret::from_bytes(&prekey.x)?;
    let x_r = x.public()?;
    let (ct1, ss1) = encapsulate(inviter.ek)?;
    let (t1, ck1, k1) = stage1(s, p_i, &ct1, &x_r, &x.agree(&inviter.x)?, &ss1)?;
    let sealed = seal(&k1, ZERO_NONCE, &t1, prekey.public.clone())?;
    let msg = [&ct1[..], &x_r[..], &sealed].concat();
    Ok((msg, Pending { prekey, ck1, t1: t1.to_vec(), peer: inviter.peer }))
}

/// Step 3: the inviter accepts the response. The contact becomes confirmed after the first ratchet message: until then someone
/// who has broken P-384 could have replayed the response.
pub fn accept(
    id: &Identity,
    s: &Key,
    own: &Prekey,
    msg: &[u8],
    now: u32,
) -> Result<(Vec<u8>, Session)> {
    let mut r = Reader::new(msg);
    let ct1 = r.take(CT)?;
    let x_r = Bytes(r.array()?);
    let dh = EcSecret::from_bytes(&own.x)?.agree(&x_r)?;
    let (t1, ck1, k1) = stage1(s, &own.public, ct1, &x_r, &dh, &own.decapsulate(ct1)?)?;
    let p_r = open(&k1, ZERO_NONCE, &t1, r.rest())?;
    let peer = check_prekey(&p_r, 1, now)?;
    if peer.x != x_r || peer.peer == id.fingerprint() {
        return Err(Error::Crypto);
    }
    let (ct2, ss2) = encapsulate(peer.ek)?;
    let k = stage2(&ck1, &t1, &p_r, &ct2, &ss2)?;
    let first = EcSecret::generate()?;
    let sealed = seal(&k.k2, ZERO_NONCE, &k.t2, first.public()?.to_vec())?;
    let session = Session {
        peer: peer.peer,
        ratchet: Ratchet::bob(&k.sk, associated_data(&k.t2), &first)?,
        send: k.q_ir,
        recv: k.q_ri,
        renew: k.renew,
    };
    Ok(([ct2, sealed].concat(), session))
}

/// The invitee finishes the handshake and can write right away.
pub fn finish(p: &Pending, msg: &[u8]) -> Result<Session> {
    let (ct2, sealed) = msg.split_at_checked(CT).ok_or(Error::Format)?;
    let t1: &[u8; 64] = p.t1.as_slice().try_into().map_err(|_| Error::Format)?;
    let k = stage2(&p.ck1, t1, &p.prekey.public, ct2, &p.prekey.decapsulate(ct2)?)?;
    let first = open(&k.k2, ZERO_NONCE, &k.t2, sealed)?;
    let first = first.try_into().map(Bytes).map_err(|_| Error::Format)?;
    Ok(Session {
        peer: p.peer,
        ratchet: Ratchet::alice(&k.sk, associated_data(&k.t2), first)?,
        send: k.q_ri,
        recv: k.q_ir,
        renew: k.renew,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::CONTENT;
    use crate::identity::Seed;

    const NOW: u32 = 1_800_000_000;

    fn id(b: u8) -> Identity {
        Identity::from_seed(&Seed::from_bytes(&[b; 32])).unwrap()
    }

    fn key(b: u8) -> Key {
        Zeroizing::new([b; 32])
    }

    #[test]
    fn full_handshake() {
        let (i, r, s) = (id(1), id(2), key(9));
        let own = Prekey::inviter(&i, NOW).unwrap();
        let (m2, pending) = respond(&r, &s, &i.fingerprint(), &own.public, NOW).unwrap();
        let (m3, mut si) = accept(&i, &s, &own, &m2, NOW).unwrap();
        let mut sr = finish(&pending, &m3).unwrap();
        assert_eq!((si.peer, sr.peer), (r.fingerprint(), i.fingerprint()));
        assert_eq!(si.send.secret(), sr.recv.secret());
        assert_eq!(si.recv.secret(), sr.send.secret());
        assert!(si.renew == sr.renew && si.renew != *si.send.secret());
        let m = sr.ratchet.encrypt(&[4; CONTENT], &[1; 24]).unwrap();
        assert_eq!(*si.ratchet.decrypt(&m, &[1; 24]).unwrap(), [4; CONTENT]);
        let m = si.ratchet.encrypt(&[5; CONTENT], &[1; 24]).unwrap();
        assert_eq!(*sr.ratchet.decrypt(&m, &[1; 24]).unwrap(), [5; CONTENT]);
    }

    #[test]
    fn attacks_on_every_step() {
        let (i, r, s) = (id(1), id(2), key(9));
        let own = Prekey::inviter(&i, NOW).unwrap();
        let fp = i.fingerprint();
        let go = |p: &[u8], s: &Key, fp: &Fingerprint, now| respond(&r, s, fp, p, now).is_ok();

        assert!(go(&own.public, &s, &fp, NOW));
        assert!(!go(&own.public, &s, &id(3).fingerprint(), NOW), "another identity");
        assert!(!go(&own.public, &s, &fp, NOW + MAX_AGE + 1), "expired");
        assert!(!go(&own.public, &s, &fp, NOW - MAX_SKEW - 1), "from the future");
        assert!(!go(&own.public[..PREKEY - 1], &s, &fp, NOW), "truncated");
        // Timestamp, P-384, ML-KEM, ECDSA signature, ML-DSA signature.
        for at in [5, 6 + IDPK, 6 + IDPK + POINT, SIGNED, SIGNED + 96] {
            let mut bad = own.public.clone();
            bad[at] ^= 1;
            assert!(!go(&bad, &s, &fp, NOW), "byte {at}");
        }
        assert!(respond(&i, &s, &fp, &own.public, NOW).is_err(), "to oneself");

        let (m2, pending) = respond(&r, &s, &fp, &own.public, NOW).unwrap();
        assert!(accept(&i, &key(8), &own, &m2, NOW).is_err(), "wrong invitation secret");
        let other = Prekey::inviter(&i, NOW).unwrap();
        assert!(accept(&i, &s, &other, &m2, NOW).is_err(), "an answer to another invitation");
        for at in [0, CT, CT + POINT, m2.len() - 1] {
            let mut bad = m2.clone();
            bad[at] ^= 1;
            assert!(accept(&i, &s, &own, &bad, NOW).is_err(), "byte {at}");
        }

        let (m3, _) = accept(&i, &s, &own, &m2, NOW).unwrap();
        for at in [0, CT, m3.len() - 1] {
            let mut bad = m3.clone();
            bad[at] ^= 1;
            assert!(finish(&pending, &bad).is_err(), "byte {at}");
        }
        assert!(finish(&pending, &m3[..100]).is_err());
        let (_, other) = respond(&r, &s, &fp, &own.public, NOW).unwrap();
        assert!(finish(&other, &m3).is_err(), "an answer for another session");
        assert!(finish(&pending, &m3).is_ok());
    }
}
