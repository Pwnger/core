//! People of whom nothing is shown any more, neither in person nor in a common group. They are not told: their letters are
//! confirmed as before. They are known by their key, so a new number of theirs changes nothing.

use crate::client::{Client, ClientError, Event, Result};
use crate::db::Tx;
use crate::identity::Fingerprint;
use crate::inbox::After;
use crate::model::{self as m, Contact};
use crate::{cards, groups, stories};

/// Everybody who is blocked.
pub(crate) fn all(t: &Tx<'_>) -> Result<Vec<Fingerprint>> {
    Ok(t.get(m::BLOCKED)?.unwrap_or_default())
}

pub(crate) fn is(t: &Tx<'_>, peer: Option<&Fingerprint>) -> Result<bool> {
    let Some(peer) = peer else { return Ok(false) };
    Ok(all(t)?.contains(peer))
}

/// In person nothing goes to them, whatever page of a program was still open. In a common group they read on.
pub(crate) fn stop(t: &Tx<'_>, chat: u32) -> Result<()> {
    let peer = Contact::load(t, chat)?.and_then(|c| c.peer);
    if is(t, peer.as_ref())? { Err(ClientError::Blocked) } else { Ok(()) }
}

impl Client {
    /// Shows nothing from the person of this contact any more, or shows them again. What came meanwhile is lost.
    pub fn block(&self, contact: u32, on: bool) -> Result<()> {
        self.shown(contact)?;
        let c: Contact = self.db.get(&m::contact(contact))?.ok_or(ClientError::NotFound)?;
        self.block_person(&c.peer.ok_or(ClientError::NotFound)?, on)
    }

    /// The same for anybody in a common group.
    pub fn block_person(&self, peer: &Fingerprint, on: bool) -> Result<()> {
        if *peer == self.fingerprint() {
            return Err(ClientError::BadInput);
        }
        let mut after = After::default();
        self.db.write(|t| {
            let mut now = all(t)?;
            now.retain(|p| p != peer);
            now.extend(on.then_some(*peer));
            t.put(m::BLOCKED, &now)?;
            let theirs = |c: &Contact| c.peer == Some(*peer);
            for mut c in groups::everyone(t)?.into_iter().filter(theirs) {
                if on {
                    stories::part(self, t, c.id, &mut after)?;
                    cards::stop(t, &mut c)?;
                }
                // What we say about ourselves stops or goes again.
                after.gone.extend(cards::tell(self, t, &c)?);
            }
            Ok::<_, ClientError>(())
        })?;
        after.events.extend([Event::Contacts, Event::Stories]);
        after.done(self);
        Ok(())
    }
}
