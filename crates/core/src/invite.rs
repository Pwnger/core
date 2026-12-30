//! §3: the one-time invitation.

use msgr_net::crypto::{Bytes, Key, expand, random};
use msgr_net::text::{decode_link, encode_link};
use msgr_net::wire::Reader;
use zeroize::Zeroizing;

use crate::envelope::Queue;
use crate::identity::Fingerprint;
use crate::model::Place;
use crate::{Error, Result};

pub(crate) const PREFIX: &str = "msgr:2:";
const VALID_DAYS: u32 = 7;

pub struct Invite {
    pub secret: Key,
    pub inviter: Fingerprint,
    pub day: u32,
    /// The address for invitations, not the main one. Its number is always zero.
    pub place: Place,
}

impl Invite {
    pub fn new(inviter: Fingerprint, day: u32, place: Place) -> Result<Self> {
        if place.number != 0 {
            return Err(Error::Format);
        }
        Ok(Self { secret: Zeroizing::new(random()?), inviter, day, place })
    }

    pub fn raw(&self) -> Zeroizing<Vec<u8>> {
        let mut raw = Zeroizing::new(Vec::with_capacity(256));
        raw.push(2);
        for part in [&self.secret[..], &self.inviter[..], &self.day.to_be_bytes()] {
            raw.extend_from_slice(part);
        }
        raw.extend(Zeroizing::new(self.place.encode()).iter());
        raw
    }

    pub fn encode(&self) -> Zeroizing<String> {
        encode_link(PREFIX, self.raw())
    }

    pub fn parse(text: &str, today: u32) -> Result<Self> {
        Self::read(&decode_link(PREFIX, text)?, today)
    }

    pub fn read(raw: &[u8], today: u32) -> Result<Self> {
        let invite = Self::whole(raw)?;
        if invite.late(today) { Err(Error::Limit) } else { Ok(invite) }
    }

    /// Of any age: whoever has joined by it still finds the contact.
    pub fn decode(text: &str) -> Result<Self> {
        Self::whole(&decode_link(PREFIX, text)?)
    }

    pub fn late(&self, today: u32) -> bool {
        self.day > today.saturating_add(1) || today >= self.day.saturating_add(VALID_DAYS)
    }

    fn whole(raw: &[u8]) -> Result<Self> {
        let mut r = Reader::new(raw);
        if r.u8()? != 2 {
            return Err(Error::Format);
        }
        let invite = Self {
            secret: Zeroizing::new(r.array()?),
            inviter: Bytes(r.array()?),
            day: r.u32()?,
            place: Place::read(&mut r)?,
        };
        r.end()?;
        // With a greater one we would take no later address from them.
        if invite.place.number != 0 {
            return Err(Error::Format);
        }
        Ok(invite)
    }

    pub fn queues(secret: &Key) -> Result<InviteQueues> {
        let queue = |label: &[u8]| Ok::<_, Error>(Queue::new(expand(&secret[..], &[label])?));
        Ok(InviteQueues {
            from_inviter: queue(b"msgr/v1/invite/q/i2r")?,
            to_inviter: queue(b"msgr/v1/invite/q/r2i")?,
        })
    }
}

#[derive(Clone)]
pub struct InviteQueues {
    pub from_inviter: Queue,
    pub to_inviter: Queue,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::MailTo;

    #[test]
    fn round_trip_and_expiry() {
        let mailbox = Some(MailTo { at: [4; 32], ticket: Zeroizing::new([5; 48]) });
        let place = Place { number: 0, service: Some([3; 32]), mailbox };
        let i = Invite::new(Bytes([2; 48]), 100, place).unwrap();
        let link = i.encode();
        let got = Invite::parse(&link, 100).unwrap();
        assert!((got.inviter, got.day) == (i.inviter, 100) && got.place == i.place);
        assert_eq!(got.secret, i.secret);
        assert!(Invite::parse(&link, 106).is_ok());
        assert_eq!(Invite::parse(&link, 107).err(), Some(Error::Limit));
        assert_eq!(Invite::parse(&link, 98).err(), Some(Error::Limit));
        assert!(Invite::parse(&link[1..], 100).is_err());
        let place = Place { number: 1, ..i.place.clone() };
        assert_eq!(Invite::new(Bytes([2; 48]), 100, place.clone()).err(), Some(Error::Format));
        let ahead = Invite { place, ..Invite::parse(&link, 100).unwrap() }.encode();
        assert_eq!(Invite::parse(&ahead, 100).err(), Some(Error::Format), "no later address");
        let q = Invite::queues(&i.secret).unwrap();
        assert_ne!(q.from_inviter.secret(), q.to_inviter.secret());
    }
}
