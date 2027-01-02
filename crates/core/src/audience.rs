//! §15: who is shown our stories. The lists of contacts are ours alone: nothing of them ever leaves the device.

use std::cmp::Reverse;
use std::collections::HashSet;

use crate::client::{Client, ClientError, Event, Result, clean_name};
use crate::db::Tx;
use crate::inbox::expired;
use crate::model::{self as m, Audience, Contact, List, Stage};
use crate::shelf::Shelf;
use crate::{blocked, groups};

const MAX_LISTS: usize = 100;

/// Whether we have met. After a return from a copy letters wait until the other side answers.
fn met(c: &Contact) -> bool {
    !c.hidden && (matches!(c.stage, Stage::Active) || c.restored)
}

/// Whether the person is ours and not merely somebody from a common group who has written to us: such a one is neither shown
/// stories meant for everybody nor told anything about us. Nor is one whom we have deleted: that we had kept stories from
/// them is forgotten by now.
pub(crate) fn known(c: &Contact) -> bool {
    met(c) && (c.written || !c.dropped && (c.via.is_none() || c.verified))
}

/// All contacts, and the numbers under which the `named` ones are there: the same person may have come anew.
fn numbers(t: &Tx<'_>, named: &HashSet<u32>) -> Result<(Vec<Contact>, HashSet<u32>)> {
    let all: Vec<Contact> = t.scan(&m::contacts())?.into_iter().map(|(_, c)| c).collect();
    let peers: HashSet<_> = all.iter().filter(|c| named.contains(&c.id)).map(|c| c.peer).collect();
    let same = |c: &&Contact| named.contains(&c.id) || c.peer.is_some() && peers.contains(&c.peer);
    let ids = all.iter().filter(same).map(|c| c.id).collect();
    Ok((all, ids))
}

/// Those who would get a story published now, also people whose chats are hidden: for them everything goes on as usual, and
/// only the screen says nothing about it. And the numbers because of which they are among them: see `shown`.
pub(crate) fn readers(t: &Tx<'_>) -> Result<(Vec<Contact>, Vec<u32>)> {
    let audience: Audience = t.get(m::AUDIENCE)?.unwrap_or_default();
    let mut chosen: HashSet<u32> = audience.people.iter().copied().collect();
    for id in &audience.lists {
        chosen.extend(t.get::<List>(&m::list(*id))?.into_iter().flat_map(|l| l.people));
    }
    let (all, named) = numbers(t, &chosen)?;
    // Chosen under a number that has not met yet, they get it under the one that has.
    let named_so = |c: &Contact| !c.hidden && chosen.contains(&c.id);
    let why = |c: &&Contact| if audience.all { known(c) } else { named_so(c) };
    let why: Vec<u32> = all.iter().filter(why).map(|c| c.id).collect();
    // Whoever is ours stays so under any number: after losing their database they may have come back through a group.
    let ours: HashSet<_> = all.iter().filter(|c| known(c)).map(|c| c.peer).collect();
    let (mut out, blocked) = (Vec::new(), blocked::all(t)?);
    for c in all.into_iter().filter(|c| c.peer.is_none_or(|peer| !blocked.contains(&peer))) {
        let is_named = named.contains(&c.id);
        if met(&c) && if audience.all { !is_named && ours.contains(&c.peer) } else { is_named } {
            out.push(c);
        }
    }
    // One person may be here under several numbers: the one that works, then the one whose session was made last. The others
    // may reach nobody any more, even if only they are in sight.
    out.sort_by_key(|c| (!matches!(c.stage, Stage::Active), Reverse((c.made, c.id))));
    let mut there = HashSet::new();
    out.retain(|c| there.insert(c.peer));
    Ok((out, why))
}

/// Under which number the screen speaks of a reader: of a hidden chat it says nothing, but the same person may be in sight
/// under another one. And they must be a reader because of a number in sight, or it would tell of the hidden one.
pub(crate) fn shown(all: &[Contact], why: &[u32], shelf: &Shelf, id: u32) -> Option<u32> {
    let peer = all.iter().find(|c| c.id == id)?.peer?;
    let seen = |c: &&Contact| c.peer == Some(peer) && why.contains(&c.id) && !shelf.veiled(c.id);
    let known = all.iter().find(seen)?.id;
    Some(if shelf.veiled(id) { known } else { id })
}

/// Another number of the same person, not one of those that are `gone` or over or that only a group needs: the one that
/// works, then the one whose session was made last.
pub(crate) fn same<K>(all: &[(K, Contact)], gone: &[Contact], who: &Contact) -> Option<u32> {
    let left = |c: &&Contact| !c.hidden && !expired(c) && gone.iter().all(|g| g.id != c.id);
    let all = all.iter().map(|(_, c)| c).filter(left);
    let same = all.filter(|c| c.peer.is_some() && c.peer == who.peer);
    same.max_by_key(|c| (matches!(c.stage, Stage::Active), met(c), c.made, c.id)).map(|c| c.id)
}

/// The contacts are gone, or only a group needs them now.
pub(crate) fn forget(t: &mut Tx<'_>, gone: &[Contact]) -> Result<()> {
    let all = t.scan::<Contact>(&m::contacts())?;
    let without = |people: Vec<u32>| {
        let mut out: Vec<u32> = Vec::new();
        for id in people {
            let id = match gone.iter().find(|g| g.id == id) {
                None => Some(id),
                // The same person under another number: what was chosen about them stays.
                Some(g) => same(&all, gone, g),
            };
            out.extend(id.filter(|id| !out.contains(id)));
        }
        out
    };
    for (key, l) in t.scan::<List>(&m::lists())? {
        t.put(&key, &List { people: without(l.people), ..l })?;
    }
    if let Some(a) = t.get::<Audience>(m::AUDIENCE)? {
        let (people, mut aside) = (without(a.people), without(a.aside));
        aside.retain(|id| !people.contains(id));
        t.put(m::AUDIENCE, &Audience { people, aside, ..a })?;
    }
    Ok(())
}

impl Client {
    /// What the person has chosen, and those who are hidden and were there: the screen does not know of them. A hidden
    /// one among `now` was on the screen when it was marked: the program has been left since.
    fn chosen(&self, t: &Tx<'_>, now: &[u32], before: &[u32]) -> Result<Vec<u32>> {
        let shelf = self.shelf()?;
        let mut out: Vec<u32> = before.iter().copied().filter(|id| shelf.veiled(*id)).collect();
        for id in now {
            let there = Contact::load(t, *id)?.is_some_and(|c| !c.hidden);
            if there && !out.contains(id) {
                out.push(*id);
            }
        }
        Ok(out)
    }

    /// Our lists of contacts, by their names.
    pub fn lists(&self) -> Result<Vec<List>> {
        let shelf = self.shelf()?;
        let mut all: Vec<List> =
            self.db.scan(&m::lists())?.into_iter().map(|(_, list)| list).collect();
        all.iter_mut().for_each(|l| l.people.retain(|id| !shelf.veiled(*id)));
        all.sort_by_key(|l| l.name.to_lowercase());
        Ok(all)
    }

    /// Makes a list, or changes the one with this number.
    pub fn put_list(&self, id: Option<u32>, name: &str, people: &[u32]) -> Result<u32> {
        let name = clean_name(name)?;
        let id = self.db.write(|t| {
            let (id, before) = match id {
                Some(id) => (id, t.get::<List>(&m::list(id))?.ok_or(ClientError::NotFound)?.people),
                None if t.keys(&m::lists())?.len() >= MAX_LISTS => {
                    return Err(ClientError::TooMany);
                }
                None => {
                    let id = t.next(m::CONTACT_COUNTER)?;
                    (u32::try_from(id).map_err(|_| ClientError::TooLarge)?, Vec::new())
                }
            };
            let people = self.chosen(t, people, &before)?;
            let mut a: Audience = t.get(m::AUDIENCE)?.unwrap_or_default();
            if a.all && a.lists.contains(&id) {
                // Kept away by the list from now on, they are not let in by what was chosen before.
                let (_, away) = numbers(t, &people.iter().copied().collect())?;
                a.aside.retain(|id| !away.contains(id));
                t.put(m::AUDIENCE, &a)?;
            }
            t.put(&m::list(id), &List { id, name, people })?;
            Ok(id)
        })?;
        self.emit(Event::Stories);
        Ok(id)
    }

    pub fn drop_list(&self, id: u32) -> Result<()> {
        self.db.write(|t| {
            let list = t.get::<List>(&m::list(id))?.ok_or(ClientError::NotFound)?;
            let mut a: Audience = t.get(m::AUDIENCE)?.unwrap_or_default();
            if a.lists.contains(&id) {
                a.lists.retain(|l| *l != id);
                if a.all {
                    // Those it kept away from our stories do not begin to see them because a name is gone.
                    a.people.extend(list.people);
                    a.people.sort_unstable();
                    a.people.dedup();
                }
                t.put(m::AUDIENCE, &a)?;
            }
            Ok::<_, ClientError>(t.del(&m::list(id))?)
        })?;
        self.emit(Event::Stories);
        Ok(())
    }

    /// Who is shown our stories.
    pub fn audience(&self) -> Result<Audience> {
        let shelf = self.shelf()?;
        let mut a: Audience = self.db.get(m::AUDIENCE)?.unwrap_or_default();
        a.people.retain(|id| !shelf.veiled(*id));
        a.aside.clear();
        Ok(a)
    }

    /// For the stories published from now on.
    pub fn set_audience(&self, all: bool, people: &[u32], lists: &[u32]) -> Result<()> {
        self.db.write(|t| {
            let (mut there, mut named) = (Vec::new(), HashSet::from_iter(people.iter().copied()));
            for id in lists.iter().collect::<HashSet<_>>() {
                let Some(list) = t.get::<List>(&m::list(*id))? else { continue };
                there.push(*id);
                if all {
                    // Kept away by a list they are kept away. To be shown stories they have to be named themselves.
                    named.extend(list.people);
                }
            }
            there.sort_unstable();
            let before: Audience = t.get(m::AUDIENCE)?.unwrap_or_default();
            // Hidden ones keep their place only while it means the same, and have it back when it does again.
            let (kept, mut aside) = if before.all == all {
                (before.people, before.aside)
            } else {
                (before.aside, self.chosen(t, &[], &before.people)?)
            };
            // Named again by the person, under whatever number, they are where they have been put.
            let (_, named) = numbers(t, &named)?;
            aside.retain(|id| !named.contains(id));
            let people = self.chosen(t, people, &kept)?;
            Ok::<_, ClientError>(
                t.put(m::AUDIENCE, &Audience { all, people, lists: there, aside })?,
            )
        })?;
        self.emit(Event::Stories);
        Ok(())
    }

    /// Those who would get a story published now. Of the hidden ones not a word until their password is named.
    pub fn readers(&self) -> Result<Vec<u32>> {
        let shelf = self.shelf()?;
        self.db.write(|t| {
            let (people, (all, why)) = (groups::everyone(t)?, readers(t)?);
            Ok(all.into_iter().filter_map(|c| shown(&people, &why, &shelf, c.id)).collect())
        })
    }
}
