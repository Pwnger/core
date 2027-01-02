//! §15: what a person says about themselves: a name, a photo with the day it was set and one line of text. It goes to each contact
//! like a letter, with a file of its own, and again after every change until they have confirmed it.

use crate::attachments::{self, File};
use crate::audience::known;
use crate::client::{Client, ClientError, Event, Mark, Result, now_ms, now_secs};
use crate::content::{Body as Wire, MessageId, PROFILE, Profile, clean_about, clean_own_name};
use crate::db::Tx;
use crate::files::{self, Blob};
use crate::media::{FACE, prepare_face};
use crate::model::{
    self as m, Body, Card, Contact, Download, Face, Kind, Message, Outgoing, Payload,
};
use crate::{blocked, outbox, places};

/// Bytes of a photo from somebody else.
const MAX_FACE: u32 = 128 << 10;

/// The number of the profile in a letter that is ready to go.
pub(crate) fn number(raw: &[u8]) -> Option<u32> {
    let head = raw.first().filter(|k| **k == PROFILE).and(raw.get(27..31))?;
    Some(u32::from_be_bytes(head.try_into().ok()?))
}

/// Tells a contact about us, if they have not confirmed what we say now. Returns the letters it replaces.
pub(crate) fn tell(client: &Client, t: &mut Tx<'_>, c: &Contact) -> Result<Vec<u64>> {
    let card: Card = t.get(m::CARD)?.unwrap_or_default();
    let ready = c.ratchet.as_ref().is_some_and(|r| r.can_send());
    // What we do not say any more goes first, whether the new one can go now or not: its photo is no longer here.
    // And nothing goes to one whom we do not take for ours any more.
    let ours = known(c) && !blocked::is(t, c.peer.as_ref())?;
    let stale = |n: u32| n != card.number || !ours;
    let old = |i: &Outgoing| matches!(&i.payload, Payload::Content { raw, .. } if number(raw).is_some_and(stale));
    let gone = outbox::cancel(client, t, c.id, old)?;
    let same = |raw: &[u8]| number(raw) == Some(card.number);
    if !ready || c.carded >= card.number || !ours || places::pending(client, t, c.id, same)? {
        return Ok(gone);
    }
    let (mut photo, mut upload) = (None, None);
    if let Some(face) = &card.photo {
        let kind = Kind::Photo { width: FACE, height: FACE };
        let u = File::new(t, 0, kind, face.blob, "")?.send(t.next(m::COUNTER)?, c.id, c.id)?;
        t.put(&m::upload(u.id), &u)?;
        (photo, upload) = (Some(m::media_content(&u)), Some(u.id));
    }
    let since = card.photo.map_or(0, |face| face.since);
    let Card { number, about, name, .. } = card;
    let body = Wire::Profile(Profile { number, since, about, name, photo });
    let Mark { chat, id, time_ms, .. } = client.mark(c.id)?;
    let mark = Mark { chat, message: None, upload, id, time_ms };
    client.enqueue_as(t, c.id, vec![body], &mark)?;
    Ok(gone)
}

/// The photo of ours that the disk has lost is taken away: nobody could get to know us while it is being looked for.
pub(crate) fn mend(t: &mut Tx<'_>) -> Result<()> {
    if let Some(mut card) = t.get::<Card>(m::CARD)?
        && let Some(face) = card.photo.take()
        && !t.has(&m::blob(face.blob))?
    {
        card.renew();
        t.put(m::CARD, &card)?;
    }
    Ok(())
}

/// A contact has said something about themselves. `true`: there is nothing to wait for, and the letter can be confirmed.
pub(crate) fn came(
    t: &mut Tx<'_>,
    c: &mut Contact,
    (id, time_ms, mark): (MessageId, u64, Vec<u8>),
    said: Profile,
) -> Result<bool> {
    // Said once more while its photo is on the way: the file they had first may be gone by now.
    let again = said.number == c.card.number && c.card.coming.is_some() && time_ms > c.card.said_ms;
    // A late copy of what has changed since. Somebody whom only a group needs is kept as well: they will not say it again when
    // the person opens a chat with them.
    if said.number <= c.card.number && !again {
        return Ok(true);
    }
    called(t, c, said.name)?;
    (c.card.number, c.card.about, c.card.said_ms) = (said.number, said.about, time_ms);
    // A day that has not come yet would stand under the photo for as long.
    let since = said.since.min(now_secs());
    if let Some(old) = c.card.coming.take() {
        attachments::forget(t, old.blob)?;
    }
    let shown = c.card.photo.map(|face| t.get::<Blob>(&m::blob(face.blob))).transpose()?.flatten();
    match said.photo {
        // No program of ours makes such a one: the former stays.
        Some(media) if !(1..=MAX_FACE).contains(&media.size) => {}
        Some(media) if shown.is_some_and(|b| b.hash == Some(media.hash)) => {
            c.card.photo = c.card.photo.map(|face| Face { since, ..face });
        }
        Some(media) => {
            let file = (media.key, media.size, media.hash);
            let blob = attachments::begin(t, Download::new((c.id, c.id), id, mark, file), false)?;
            c.card.coming = Some(Face { blob, since });
            return Ok(false);
        }
        None => {
            if let Some(old) = c.card.photo.take() {
                files::drop_blob(t, old.blob)?;
            }
        }
    }
    Ok(true)
}

/// The first name they give themselves is the one they are shown under, if the person has not named them. A later one is
/// only told in the chat: with the name and the photo of somebody else they would pass for that one.
fn called(t: &mut Tx<'_>, c: &mut Contact, name: String) -> Result<()> {
    // Not by the number: that one starts anew after a restore from a copy.
    let first = c.card.said_ms == 0;
    let before = std::mem::replace(&mut c.card.name, name.clone());
    if name.is_empty() || name == before || name == c.name {
        return Ok(());
    }
    if c.name.is_empty() {
        c.name = name;
    } else if !first && !c.hidden {
        let seq = t.next(m::COUNTER)?;
        let line = Message::new(seq, now_ms(), Body::Called(name), None);
        t.put(&m::message(c.id, seq), &line)?;
    }
    Ok(())
}

/// Their photo is not waited for any longer. `false`: it was not the photo of this contact.
pub(crate) fn missed(t: &mut Tx<'_>, c: &mut Contact, blob: u64) -> Result<bool> {
    // They will say it again, and then it must not look like something we know.
    let its = arrived(t, c, blob, false)?;
    c.card.number = c.card.number.saturating_sub(u32::from(its));
    Ok(its)
}

/// A new photo of theirs that is on its way is not to be shown.
pub(crate) fn stop(t: &mut Tx<'_>, c: &mut Contact) -> Result<()> {
    if let Some(blob) = c.card.coming.map(|face| face.blob) {
        missed(t, c, blob)?;
        attachments::forget(t, blob)?;
        c.save(t)?;
    }
    Ok(())
}

/// The file has come: `whole` if it is what was said. `false`: it was not the photo of this contact.
pub(crate) fn arrived(t: &mut Tx<'_>, c: &mut Contact, blob: u64, whole: bool) -> Result<bool> {
    let Some(face) = c.card.coming.take_if(|face| face.blob == blob) else { return Ok(false) };
    if whole && let Some(old) = c.card.photo.replace(face) {
        files::drop_blob(t, old.blob)?;
    }
    Ok(true)
}

/// What they have said about themselves goes with them.
pub(crate) fn forget(t: &mut Tx<'_>, c: &mut Contact) -> Result<()> {
    let Card { photo, coming, .. } = std::mem::take(&mut c.card);
    if let Some(face) = photo {
        files::drop_blob(t, face.blob)?;
    }
    if let Some(face) = coming {
        attachments::forget(t, face.blob)?;
    }
    c.carded = 0;
    Ok(())
}

pub(crate) fn told(t: &mut Tx<'_>, contact: u32, number: u32) -> Result<()> {
    let Some(mut c) = Contact::load(t, contact)? else { return Ok(()) };
    c.carded = c.carded.max(number);
    Ok(c.save(t)?)
}

impl Card {
    /// After a return from a copy our contacts remember a later one than we do. The clock is always ahead of both.
    fn renew(&mut self) {
        self.number = now_secs().max(self.number.saturating_add(1));
    }
}

impl Client {
    /// What we say about ourselves.
    pub fn card(&self) -> Result<Card> {
        Ok(self.db.get(m::CARD)?.unwrap_or_default())
    }

    fn change_card(&self, f: impl FnOnce(&mut Tx<'_>, &mut Card) -> Result<()>) -> Result<()> {
        let gone = self.db.write(|t| {
            let mut card: Card = t.get(m::CARD)?.unwrap_or_default();
            f(t, &mut card)?;
            card.renew();
            t.put(m::CARD, &card)?;
            let mut gone = Vec::new();
            for (_, c) in t.scan::<Contact>(&m::contacts())? {
                gone.extend(tell(self, t, &c)?);
            }
            Ok::<_, ClientError>(gone)
        })?;
        self.live().outbox.retain(|seq, _| !gone.contains(seq));
        self.reread();
        self.emit(Event::Contacts);
        Ok(())
    }

    /// One line, not longer than `content::ABOUT` characters: the rest is cut off, and so is all that is not plain text.
    pub fn set_about(&self, text: &str) -> Result<()> {
        let about = clean_about(text);
        if self.card()?.about == about {
            return Ok(());
        }
        self.change_card(|_, card| {
            card.about = about;
            Ok(())
        })
    }

    /// What we call ourselves, not longer than `content::OWN_NAME` characters.
    pub fn set_name(&self, text: &str) -> Result<()> {
        let name = clean_own_name(text);
        if self.card()?.name == name {
            return Ok(());
        }
        self.change_card(|_, card| {
            card.name = name;
            Ok(())
        })
    }

    /// The middle of this picture becomes our photo. `None` takes the former one away.
    pub fn set_photo(&self, picture: Option<&[u8]>) -> Result<()> {
        let blob = match picture.map(prepare_face).transpose()? {
            Some(photo) => {
                let blob = self.new_file()?;
                self.write_file(blob, 0, &photo)?;
                Some((blob, self.hashed(blob, Kind::Photo { width: FACE, height: FACE })?))
            }
            None => None,
        };
        self.change_card(|t, card| {
            let old = card.photo.take();
            if let Some((blob, whole)) = blob {
                // It is to stay: the key may lie with the file.
                let key = Some(files::key(t, blob)?);
                t.put(&m::blob(blob), &Blob { loose: false, key, ..whole })?;
                t.gone.push(blob);
                card.photo = Some(Face { blob, since: now_secs() });
            }
            if let Some(old) = old {
                // Those who are still loading it get the new one instead.
                files::drop_blob(t, old.blob)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests;
