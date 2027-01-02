//! §6: an envelope of 2768 bytes, indistinguishable from random ones from outside, and queue addresses.

use msgr_net::crypto::{Key, TAG, ZERO_NONCE, expand, hkdf, open, random, seal, short_hash};
use msgr_net::net::Onion;
pub use msgr_net::store::ENVELOPE;
use msgr_net::store::{Hint, Token};
use msgr_net::wire::{Reader, pad};

use crate::{Error, Result};

const SALT: usize = 24;
pub type Salt = [u8; SALT];
pub const PLAIN: usize = ENVELOPE - SALT - TAG;
const FRAGMENT: usize = PLAIN - 14;
const MAX_FRAGMENTS: usize = 8;
const MAX_ASSEMBLIES: usize = 8;

pub fn new_salt() -> Result<Salt> {
    random()
}

/// The secret of one one-way queue: the addresses and the envelope key are derived from it.
#[derive(Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Queue(Key);

impl Queue {
    pub fn new(secret: Key) -> Self {
        Self(secret)
    }

    pub fn secret(&self) -> &Key {
        &self.0
    }

    /// The queue name at service or mailbox `at`. It says nothing about other addresses.
    pub fn token(&self, at: &Onion) -> Result<Token> {
        Ok(*expand(&self.0[..], &[b"msgr/v2/tok", at])?)
    }

    /// The key of the request that an outsider carries to service `at`, and the hint by which it is found.
    pub fn errand(&self, at: &Onion) -> Result<(Key, Hint)> {
        let name = expand::<32>(&self.0[..], &[b"msgr/v2/errand/hint", at])?;
        let mut hint = [0; 48];
        for (o, b) in hint.iter_mut().zip(name.iter()) {
            *o = *b;
        }
        Ok((expand(&self.0[..], &[b"msgr/v2/errand/key", at])?, hint))
    }

    fn key(&self, salt: &[u8]) -> Result<Key> {
        let base = expand::<32>(&self.0[..], &[b"msgr/v1/envkey"])?;
        hkdf(salt, &base[..], &[b"msgr/v1/env"])
    }

    pub fn seal(&self, plain: Vec<u8>, salt: &Salt) -> Result<Vec<u8>> {
        if plain.len() != PLAIN {
            return Err(Error::Format);
        }
        let ct = seal(&*self.key(salt)?, ZERO_NONCE, &[], plain)?;
        Ok([&salt[..], &ct].concat())
    }

    pub fn open(&self, envelope: &[u8]) -> Result<(Vec<u8>, Salt)> {
        if envelope.len() != ENVELOPE {
            return Err(Error::Format);
        }
        let (salt, ct) = envelope.split_first_chunk::<SALT>().ok_or(Error::Format)?;
        Ok((open(&*self.key(salt)?, ZERO_NONCE, &[], ct)?, *salt))
    }
}

pub struct Fragment {
    pub step: u8,
    id: [u8; 8],
    index: u8,
    total: u8,
    data: Vec<u8>,
}

fn message_id(msg: &[u8]) -> [u8; 8] {
    short_hash(&[msg])
}

/// Cuts a handshake message into envelope plaintexts.
pub fn fragments(step: u8, msg: &[u8]) -> Result<Vec<Vec<u8>>> {
    let chunks: Vec<&[u8]> = msg.chunks(FRAGMENT).collect();
    if chunks.is_empty() || chunks.len() > MAX_FRAGMENTS {
        return Err(Error::Limit);
    }
    let total = u8::try_from(chunks.len()).map_err(|_| Error::Limit)?;
    let id = message_id(msg);
    (0..total)
        .zip(chunks)
        .map(|(index, c)| {
            let len = u16::try_from(c.len()).map_err(|_| Error::Limit)?.to_be_bytes();
            pad([&[2, step][..], &id, &[index, total], &len, c].concat(), PLAIN)
        })
        .collect()
}

pub fn parse_fragment(plain: &[u8]) -> Result<Fragment> {
    let mut r = Reader::new(plain);
    let (kind, step, id) = (r.u8()?, r.u8()?, r.array()?);
    let (index, total, len) = (r.u8()?, r.u8()?, r.u16()?);
    let size = usize::from(len);
    if kind != 2
        || !(1..=3).contains(&step)
        || index >= total
        || usize::from(total) > MAX_FRAGMENTS
        || size > FRAGMENT
        || index + 1 < total && size != FRAGMENT
    {
        return Err(Error::Format);
    }
    Ok(Fragment { step, id, index, total, data: r.take(size)?.to_vec() })
}

/// Assembly of handshake messages. Whoever intercepted the link can write to the same queue, so parts of different
/// messages are not mixed, and the finished one is checked against the hash.
#[derive(Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Assembly(Vec<(u8, [u8; 8], Parts)>);

type Parts = Vec<Option<Vec<u8>>>;

impl Assembly {
    pub fn add(&mut self, f: Fragment) -> Option<Vec<u8>> {
        let same = |(step, id, parts): &(u8, [u8; 8], Parts)| {
            (*step, *id, parts.len()) == (f.step, f.id, f.total.into())
        };
        let at = self.0.iter().position(same).unwrap_or_else(|| {
            if self.0.len() >= MAX_ASSEMBLIES {
                self.0.remove(0);
            }
            self.0.push((f.step, f.id, vec![None; f.total.into()]));
            self.0.len() - 1
        });
        let (.., parts) = self.0.get_mut(at)?;
        *parts.get_mut(usize::from(f.index))? = Some(f.data);
        let msg = parts.iter().cloned().collect::<Option<Vec<_>>>()?.concat();
        self.0.remove(at);
        (message_id(&msg) == f.id).then_some(msg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zeroize::Zeroizing;

    #[test]
    fn envelope_rejects_changes() {
        let q = Queue::new(Zeroizing::new([1; 32]));
        let e = q.seal(vec![5; PLAIN], &[1; 24]).unwrap();
        assert_eq!(e.len(), ENVELOPE);
        assert_eq!(q.open(&e).unwrap(), (vec![5; PLAIN], [1; 24]));
        for i in [0, SALT, ENVELOPE - 1] {
            let mut bad = e.clone();
            bad[i] ^= 1;
            assert!(q.open(&bad).is_err());
        }
        assert!(q.open(&e[..ENVELOPE - 1]).is_err());
        assert!(Queue::new(Zeroizing::new([2; 32])).open(&e).is_err());
    }

    #[test]
    fn names_differ_by_address_and_purpose() {
        let q = Queue::new(Zeroizing::new([1; 32]));
        let tok = q.token(&[1; 32]).unwrap();
        assert_ne!(tok, q.token(&[2; 32]).unwrap());
        let (key, hint) = q.errand(&[1; 32]).unwrap();
        assert!(hint[..32] != tok && hint[32..] == [0; 16] && *key != tok);
        assert_ne!(hint, q.errand(&[2; 32]).unwrap().1);
    }

    #[test]
    fn fragments_assemble_in_any_order() {
        let msg: Vec<u8> = (0..10_764u32).map(|i| i as u8).collect();
        let mut plains = fragments(3, &msg).unwrap();
        plains.reverse();
        let junk = fragments(3, &[7; 9000]).unwrap();
        let mut a = Assembly::default();
        assert!(a.add(parse_fragment(&junk[0]).unwrap()).is_none());
        let got: Vec<_> = plains.iter().filter_map(|p| a.add(parse_fragment(p).unwrap())).collect();
        assert_eq!(got, [msg]);
        assert_eq!(plains.len(), 4);
        assert!(fragments(1, &vec![0; FRAGMENT * MAX_FRAGMENTS + 1]).is_err());
        for tail in [[3, 3, 0, 0], [0, 1, 0xff, 0xff], [0, 9, 0, 1]] {
            assert!(parse_fragment(&[&[2, 1][..], &[0; 8], &tail].concat()).is_err());
        }
        // A short piece in the middle, a step that does not exist, and pieces of two steps.
        plains.reverse();
        let change = |at: usize, to: u8| {
            let mut bad = plains[0].to_vec();
            bad[at] = to;
            parse_fragment(&bad)
        };
        assert!(change(13, 0).is_err() && change(1, 0).is_err() && change(1, 4).is_err());
        a.add(change(1, 2).unwrap());
        assert!(plains[1..].iter().all(|p| a.add(parse_fragment(p).unwrap()).is_none()));
    }
}
