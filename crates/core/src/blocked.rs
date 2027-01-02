//! People of whom nothing is shown any more, neither in person nor in a common group. They are not told: their letters are
//! confirmed as before. They are known by their key, so a new number of theirs changes nothing.

use std::collections::HashMap;

use crate::client::{Client, ClientError, Event, Result, member_name};
use crate::db::Tx;
use crate::identity::Fingerprint;
use crate::inbox::After;
use crate::model::{self as m, Contact, Face, Group};
use crate::{cards, groups, stories};

/// All of them, the last one at the end, each with the name for the list. Without it they are known only from what is hidden.
pub(crate) type Blocked = Vec<(Fingerprint, Option<String>)>;

pub struct BlockedView {
    pub peer: Fingerprint,
    pub name: String,
    pub photo: Option<Face>,
}

/// Everybody who is blocked.
pub(crate) fn all(t: &Tx<'_>) -> Result<Vec<Fingerprint>> {
    Ok(peers(t.get(m::BLOCKED)?))
}

pub(crate) fn peers(all: Option<Blocked>) -> Vec<Fingerprint> {
    all.unwrap_or_default().into_iter().map(|(peer, _)| peer).collect()
}

/// Renews the names for the list before a chat is hidden or goes: later there is nowhere to take them from. What is hidden must
/// not be given away by this list either, not even after it has been deleted.
pub(crate) fn note(client: &Client, t: &mut Tx<'_>) -> Result<()> {
    let mut all: Blocked = t.get(m::BLOCKED)?.unwrap_or_default();
    if all.is_empty() {
        return Ok(());
    }
    let shelf = client.shelf_of(t.scan(&m::corners())?);
    let (people, crowds) = (groups::everyone(t)?, groups::all(t)?);
    let open = client.in_sight(&people, &crowds, |id| !shelf.hidden(id));
    let known = client.in_sight(&people, &crowds, |_| true);
    for (peer, name) in all.iter_mut().filter(|(peer, _)| known.contains_key(peer)) {
        *name = open.get(peer).map(|(name, _)| name.clone());
    }
    Ok(t.put(m::BLOCKED, &all)?)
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
    /// Who is seen in the chats that `may` lets through, and how.
    fn in_sight(
        &self,
        people: &[Contact],
        crowds: &[Group],
        may: impl Fn(u32) -> bool,
    ) -> HashMap<Fingerprint, (String, Option<Face>)> {
        let crowds = crowds.iter().filter(|g| g.shown && may(g.id));
        let crowds = crowds.filter(|g| groups::from_somebody(g, people, &may));
        let members = crowds.flat_map(|g| &g.members);
        let members = members.map(|e| (e.peer, (member_name(&e.name), None)));
        let people = people.iter().filter(|c| !c.hidden && may(c.id));
        // After the members: here we have given the name ourselves.
        let people = people.filter_map(|c| Some((c.peer?, (self.title(c), c.card.photo))));
        members.chain(people).collect()
    }

    /// Everybody who is blocked, the last one first. Of a person from a hidden chat nothing is said while it is out of sight.
    pub fn blocked(&self) -> Result<Vec<BlockedView>> {
        // At one moment: a hidden chat that is being deleted must not be found without its mark.
        let (all, corners, people, crowds) = self.db.view(|v| {
            let all: Option<Blocked> = v.get(m::BLOCKED)?;
            let (people, crowds) = (v.scan::<Contact>(&m::contacts())?, v.scan(&m::groups())?);
            Ok((all.unwrap_or_default(), v.scan(&m::corners())?, people, crowds))
        })?;
        let shelf = self.shelf_of(corners);
        let people: Vec<_> = people.into_iter().map(|(_, c)| c).collect();
        let crowds: Vec<_> = crowds.into_iter().map(|(_, g)| g).collect();
        let seen = self.in_sight(&people, &crowds, |id| !shelf.veiled(id));
        let view = |(peer, kept): (Fingerprint, Option<String>)| {
            let (name, photo) = seen.get(&peer).cloned().or_else(|| Some((kept?, None)))?;
            Some(BlockedView { peer, name, photo })
        };
        Ok(all.into_iter().rev().filter_map(view).collect())
    }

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
            let mut now: Blocked = t.get(m::BLOCKED)?.unwrap_or_default();
            now.retain(|(p, _)| p != peer);
            now.extend(on.then_some((*peer, None)));
            t.put(m::BLOCKED, &now)?;
            note(self, t)?;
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
