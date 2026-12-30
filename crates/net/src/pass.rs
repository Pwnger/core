//! §8: rights to a mailbox. The box stores neither users nor issued rights: everything
//! is checked with its key, so a restart cancels nothing.

use zeroize::Zeroizing;

use crate::crypto::{Key, expand, same};
use crate::store::{Hint, Pass, Ticket};
use crate::{Error, Result};

/// The ticket of the owner: such records wait not for them but for the contact who will come for them.
pub const OWNER: u64 = 0;

/// The open part of a pass: term, size and number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Terms {
    /// The last day it is valid.
    pub until: u32,
    pub megabytes: u32,
    pub serial: u64,
}

impl Terms {
    fn encode(self) -> [u8; 16] {
        let mut out = [0; 16];
        let parts = [&self.until.to_be_bytes()[..], &self.megabytes.to_be_bytes()];
        for (o, b) in out.iter_mut().zip(parts.concat().iter().chain(&self.serial.to_be_bytes())) {
            *o = *b;
        }
        out
    }

    fn decode(raw: &[u8; 16]) -> Self {
        let raw = u128::from_be_bytes(*raw);
        Self { until: (raw >> 96) as u32, megabytes: (raw >> 64) as u32, serial: raw as u64 }
    }
}

fn secret(key: &Key, terms: Terms) -> Result<Key> {
    expand(&key[..], &[b"msgr/v2/pass", &terms.encode()])
}

fn mac(secret: &[u8], writer: u64) -> Result<Zeroizing<[u8; 24]>> {
    expand(secret, &[b"msgr/v2/ticket", &writer.to_be_bytes()])
}

/// Issues a pass. The host of the box does it with their key.
pub fn issue(key: &Key, terms: Terms) -> Result<Pass> {
    let raw = Zeroizing::new([&terms.encode()[..], &secret(key, terms)?[..]].concat());
    raw[..].try_into().map_err(|_| Error::Format)
}

fn split(raw: &[u8; 48]) -> Result<(Terms, &[u8; 32])> {
    let (terms, rest) = raw.split_first_chunk().ok_or(Error::Format)?;
    Ok((Terms::decode(terms), rest.try_into().map_err(|_| Error::Format)?))
}

/// Whom the pass belongs to. A forgery and an expired term are errors.
pub fn check_pass(key: &Key, pass: &Pass, today: u32) -> Result<Terms> {
    let (terms, given) = split(pass)?;
    if terms.until >= today && same(&secret(key, terms)?[..], given) {
        Ok(terms)
    } else {
        Err(Error::Crypto)
    }
}

pub fn terms(pass: &Pass) -> Result<Terms> {
    Ok(split(pass)?.0)
}

/// A ticket for one writer. The owner makes it alone, the box knows nothing about it.
pub fn ticket(pass: &Pass, writer: u64) -> Result<Ticket> {
    let (terms, secret) = split(pass)?;
    let mac = mac(secret, writer)?;
    let raw = Zeroizing::new([&terms.encode()[..], &writer.to_be_bytes(), &mac[..]].concat());
    raw[..].try_into().map_err(|_| Error::Format)
}

/// Whose box it is and who is writing.
pub fn check_ticket(key: &Key, ticket: &Ticket, today: u32) -> Result<(Terms, u64)> {
    let (terms, rest) = split(ticket)?;
    let (writer, given) = rest.split_first_chunk().ok_or(Error::Format)?;
    let writer = u64::from_be_bytes(*writer);
    if terms.until >= today && same(&mac(&secret(key, terms)?[..], writer)?[..], given) {
        Ok((terms, writer))
    } else {
        Err(Error::Crypto)
    }
}

/// The open part of a ticket: the box restores the whole ticket from it, and it is no help to an outsider.
pub fn hint(ticket: &Ticket) -> Hint {
    let mut out = [0; 48];
    for (o, b) in out.iter_mut().zip(ticket.iter().take(24)) {
        *o = *b;
    }
    out
}

/// The key of a request that an outsider carries.
pub fn errand_key(ticket: &Ticket) -> Result<Key> {
    expand(ticket, &[b"msgr/v2/errand"])
}

pub fn by_hint(key: &Key, hint: &Hint, today: u32) -> Result<Ticket> {
    let (terms, rest) = split(hint)?;
    let writer = u64::from_be_bytes(*rest.first_chunk().ok_or(Error::Format)?);
    if terms.until < today {
        return Err(Error::Crypto);
    }
    ticket(&issue(key, terms)?, writer)
}

#[cfg(test)]
mod tests {
    use zeroize::Zeroizing;

    use super::*;

    #[test]
    fn rights_are_checked_without_any_database() {
        let key = Zeroizing::new([1; 32]);
        let mine = Terms { until: 100, megabytes: 500, serial: 0x0102_0304_0506_0708 };
        let pass = issue(&key, mine).unwrap();
        assert_eq!(check_pass(&key, &pass, 100), Ok(mine));
        assert_eq!(terms(&pass), Ok(mine));
        assert!(check_pass(&key, &pass, 101).is_err(), "expired");
        assert!(check_pass(&Zeroizing::new([2; 32]), &pass, 1).is_err(), "another box");
        let given = ticket(&pass, 7).unwrap();
        assert_eq!(check_ticket(&key, &given, 100), Ok((mine, 7)));
        assert!(check_ticket(&key, &given, 101).is_err());
        assert!(check_pass(&key, &given, 1).is_err(), "a ticket is not a pass");
        assert!(check_ticket(&key, &pass, 1).is_err(), "and a pass is not a ticket");
        let shown = hint(&given);
        assert!(check_ticket(&key, &shown, 1).is_err(), "an outsider does not learn the ticket");
        assert_eq!(by_hint(&key, &shown, 100), Ok(given));
        assert!(by_hint(&key, &shown, 101).is_err());
        for i in 0..48 {
            let (mut p, mut t) = (pass, given);
            p[i] ^= 1;
            t[i] ^= 1;
            assert!(check_pass(&key, &p, 1).is_err(), "{i}");
            assert!(check_ticket(&key, &t, 1).is_err(), "{i}");
        }
    }
}
