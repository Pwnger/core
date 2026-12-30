//! §3.1: verification in person. People cannot be confirmed to each other over the same link: whoever replaced the link would
//! replace the confirmation too. But a code captured by the camera straight from the screen cannot be replaced.

use msgr_net::crypto::{expand, same};
use msgr_net::text::{decode_link, encode_link};
use zeroize::Zeroizing;

use crate::client::{Client, ClientError, Result, now_secs};
use crate::content::{Body, Glimpse};
use crate::db::{DbError, Tx};
use crate::model::{self as m, Settings};

/// The mark on the screen changes with this step, in seconds.
pub const STEP: u32 = 30;
/// Older than this means it was captured not from a screen but from a photo or a printout. The margin is for clocks that run
/// fast.
const FRESH: u32 = 120 / STEP;
/// We wait this many steps for the answer: the connection over Tor is slow.
const ANSWER: u32 = 600 / STEP;
const SEE: &str = "msgrsee:1:";

fn glimpse(s: &Settings, contact: u32, slot: u32) -> Result<Glimpse> {
    let label = [&b"msgr/v1/screen"[..], &contact.to_be_bytes(), &slot.to_be_bytes()];
    Ok(Glimpse { slot, tag: *expand(&s.seed[..], &label)? })
}

/// Whether this person has seen our screen recently.
pub(crate) fn seen(t: &Tx<'_>, contact: u32, g: &Glimpse) -> Result<bool> {
    let s: Settings = t.get(m::SETTINGS)?.ok_or(DbError::Damaged)?;
    let fresh = (now_secs() / STEP).abs_diff(g.slot) <= ANSWER;
    Ok(fresh && same(&glimpse(&s, contact, g.slot)?.tag, &g.tag))
}

impl Client {
    /// An invitation to show on the screen. The mark in it lives for half a minute and is not part of a copy of the link.
    pub fn live_code(&self, contact: u32, link: &str) -> Result<Zeroizing<String>> {
        let Glimpse { slot, tag } = glimpse(&self.settings()?, contact, now_secs() / STEP)?;
        let raw = Zeroizing::new([&slot.to_be_bytes()[..], &tag].concat());
        Ok(Zeroizing::new(format!("{link}#{}", *encode_link("", raw))))
    }

    /// An invitation captured by our camera. A code from a live screen verifies both: our fingerprint arrives together with the
    /// mark, which only the one who captured it has seen.
    pub fn meet(&self, code: &str, name: &str) -> Result<u32> {
        let id = self.join(code, name)?;
        let Some(raw) = code.split_once('#').and_then(|(_, raw)| decode_link("", raw).ok()) else {
            return Ok(id);
        };
        let Some((slot, tag)) = raw.split_first_chunk::<4>() else { return Ok(id) };
        let (slot, Ok(tag)) = (u32::from_be_bytes(*slot), tag.try_into()) else { return Ok(id) };
        if (now_secs() / STEP).abs_diff(slot) <= FRESH {
            // The answer first: without it the inviter would not learn that they were verified.
            self.db.write(|t| self.enqueue(t, id, vec![Body::Met(Glimpse { slot, tag })]))?;
            // Perhaps somebody in a hidden chat.
            self.verify(id, true)?;
        }
        Ok(id)
    }

    /// The safety code to show on the screen.
    pub fn safety_mark(&self, contact: u32) -> Result<Option<String>> {
        Ok(self.safety_code(contact)?.map(|code| format!("{SEE}{}", code.replace(' ', ""))))
    }

    /// Compares the code captured from the other person's screen with our own. A match means the contact is verified.
    pub fn compare(&self, contact: u32, scanned: &str) -> Result<bool> {
        if !scanned.starts_with(SEE) {
            return Err(ClientError::BadInput);
        }
        let ours = self.safety_mark(contact)?.ok_or(ClientError::NotFound)?;
        let matches = ours == scanned.trim();
        self.set_verified(contact, matches)?;
        Ok(matches)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::{carry, people};

    #[test]
    fn a_code_read_from_the_screen_verifies_both() {
        let (_dir, all) = people("meeting", 3);
        let [a, b, c] = &all[..] else { panic!() };
        let verified = |x: &Client, id| {
            let all = x.contacts().unwrap();
            all.into_iter().find(|c| c.id == id).unwrap().verified
        };
        let talk = |x: &Client| {
            for _ in 0..4 {
                carry(a, x);
                carry(x, a);
            }
        };
        let (id, link) = a.invite("Борис").unwrap();
        let code = a.live_code(id, &link).unwrap();
        assert_ne!(*code, *a.live_code(id + 1, &link).unwrap());
        b.meet(&code, "Анна").unwrap();
        talk(b);
        assert!(verified(b, 1) && verified(a, id));
        // The same person met once more under another name is no less known.
        let (twin, link) = a.invite("Боря").unwrap();
        b.meet(&link, "Аня").unwrap();
        talk(b);
        assert!(a.safety_code(twin).unwrap().is_some());
        a.set_verified(id, false).unwrap();
        assert!(!verified(a, twin));
        let mark = glimpse(&a.settings().unwrap(), id, now_secs() / STEP).unwrap();
        b.db.write(|t| b.enqueue(t, 1, vec![Body::Met(mark)])).unwrap();
        talk(b);
        assert!(verified(a, id) && verified(a, twin));

        // An old photo of the screen, a plain link and someone else's mark confirm nothing.
        let forged = |slot: u32, tag: [u8; 16]| {
            let raw = [&slot.to_be_bytes()[..], &tag].concat();
            encode_link("", Zeroizing::new(raw)).to_string()
        };
        let now = now_secs() / STEP;
        for (n, tail) in [String::new(), forged(now - FRESH - 1, [0; 16]), "мусор".into()]
            .into_iter()
            .enumerate()
        {
            let (id, link) = a.invite("Вера").unwrap();
            let theirs = c.meet(&format!("{}#{tail}", *link), "Анна").unwrap();
            talk(c);
            assert!(a.safety_code(id).unwrap().is_some());
            assert!(!verified(c, theirs) && !verified(a, id), "{n}");
        }
        let (id, link) = a.invite("Вера").unwrap();
        c.meet(&format!("{}#{}", *link, forged(now, [0; 16])), "Анна").unwrap();
        talk(c);
        assert!(!verified(a, id), "it did not see the code on our screen");
        let old = glimpse(&a.settings().unwrap(), id, now - ANSWER - 1).unwrap();
        assert!(!a.db.write(|t| seen(t, id, &old)).unwrap());

        // With an acquaintance the safety code is compared.
        let mine = a.safety_mark(id).unwrap().unwrap();
        assert!(a.compare(id, &mine).unwrap() && verified(a, id));
        let foreign = b.safety_mark(1).unwrap().unwrap();
        assert!(!a.compare(id, &foreign).unwrap() && !verified(a, id));
        assert_eq!(a.compare(id, &link).err(), Some(ClientError::BadInput));
    }
}
