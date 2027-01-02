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

/// Renews the names for the list before a chat or a person in it goes: later there is nowhere to take them from. What is hidden
/// must not be given away by this list either, not even after it has been deleted, so the chat that is being hidden takes the
/// names with it. Nothing else does: that a name goes would tell that a hidden chat holds it too.
pub(crate) fn note(client: &Client, t: &mut Tx<'_>, hiding: Option<u32>) -> Result<()> {
    let mut all: Blocked = t.get(m::BLOCKED)?.unwrap_or_default();
    if all.is_empty() {
        return Ok(());
    }
    let shelf = client.shelf_of(t.scan(&m::corners())?);
    let (people, crowds) = (groups::everyone(t)?, groups::all(t)?);
    let open = client.in_sight(&people, &crowds, |id| !shelf.hidden(id));
    let goes = client.in_sight(&people, &crowds, |id| Some(id) == hiding);
    for (peer, name) in &mut all {
        match open.get(peer) {
            Some((now, _)) => *name = Some(now.clone()),
            None if goes.contains_key(peer) => *name = None,
            None => {}
        }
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
        let guests = crowds.clone().flat_map(groups::awaited);
        let guests = guests.map(|x| (x.peer, groups::unnamed(&x.peer), None));
        let members = crowds.flat_map(|g| &g.members);
        let members = members.map(|e| (e.peer, member_name(&e.name), None));
        let people = people.iter().filter(|c| !c.hidden && may(c.id));
        let (named, nameless): (Vec<_>, Vec<_>) = people.partition(|c| !c.name.is_empty());
        let person = |c: &Contact| Some((c.peer?, self.title(c), c.card.photo));
        // The name we have given ourselves comes last and stays.
        let all = guests.chain(nameless.into_iter().filter_map(person));
        let all = all.chain(members).chain(named.into_iter().filter_map(person));
        let mut seen = HashMap::new();
        for (peer, name, photo) in all {
            let before = seen.insert(peer, (name, photo)).and_then(|(_, photo)| photo);
            if let Some((_, photo)) = seen.get_mut(&peer) {
                *photo = photo.or(before);
            }
        }
        seen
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
            if !on {
                now.retain(|(p, _)| p != peer);
            } else if now.iter().all(|(p, _)| p != peer) {
                now.push((*peer, None));
            }
            t.put(m::BLOCKED, &now)?;
            note(self, t, None)?;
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
