//! §12: groups. There is no new cryptography: a letter goes to every member separately, and the creator keeps the member
//! list. The creator also introduces those who do not know each other.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use msgr_net::crypto::{Bytes, Digest, h384, random};
use zeroize::Zeroizing;

use crate::attachments::{self, File};
use crate::blocked;
use crate::client::{
    Client, ClientError, Event, Mark, Result, clean_name, member_name, now_ms, now_secs, today,
};
use crate::content::{
    AFFAIR, Affair, Body as Wire, Content, Entry, GroupId, MAX_MEMBERS, ROSTER, Roster, Seat,
    group_id, leads, letter_tag, split_list, split_text, turn,
};
use crate::db::Tx;
use crate::handshake::Prekey;
use crate::identity::Fingerprint;
use crate::inbox::{self, After, PROOF_DAYS, expired};
use crate::invite::Invite;
use crate::model::{
    self as m, About, Body, Called, Contact, Corner, Download, Draft, Group, Guest, Later, Message,
    Outgoing, Partial, Payload, Stage, Standing, Timer,
};
use crate::outbox::{self, GIVE_UP_MS, cancel, kind};
use crate::reactions;
use crate::shelf::Shelf;
use crate::{fading, files};

/// Group invitations from one person that we have not answered yet.
const MAX_INVITES: usize = 8;
/// Letters from one person that are waiting for a new member list.
const MAX_HELD: usize = 64;
/// So far ahead of the clock may the epoch of a list be: a return from a copy adds a sixteenth of this. More is an
/// attempt to use the numbers up.
const MAX_AHEAD: u32 = 1 << 20;
/// What is believed from others than the leader is half of that: the lists that follow must not reach the limit themselves.
const MAX_HEARD: u32 = MAX_AHEAD / 2;
const HOUR_MS: u64 = 3_600_000;
/// From so many members on, those who agree are let in together, once in so many pauses: ten minutes. Every list goes to
/// every member, and a hundred of them in an hour would be more than all the letters.
const CROWD: usize = 16;
const ROUND: u32 = 40;
/// We do not ask for an acquaintance with one person, or send them new invitations, more often than this.
const ASK_MS: u64 = 20 * HOUR_MS;
/// This many completed hidden contacts with one person we keep: their last one may not be the same as ours if the two got
/// acquainted twice at once.
const TWINS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupView {
    pub id: u32,
    pub name: String,
    /// Our name in the group.
    pub me: String,
    pub leads: bool,
    pub standing: Standing,
    pub unread: u32,
    pub members: Vec<MemberView>,
    /// Who is invited and has not answered yet.
    pub invited: Vec<MemberView>,
    /// The leader's name in our contacts or in the list.
    pub leader: String,
    /// Members see different lists: the leader or one of them is cheating.
    pub split: bool,
    /// There is a list newer than ours, but the leader has not sent it yet.
    pub stale: bool,
    /// We lead it and came back from a copy: the list has to be looked through, see `Client::confirm_group`.
    pub unsure: bool,
    pub pinned: bool,
    /// Hidden, and visible now only because its password was given.
    pub hidden: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberView {
    pub peer: Fingerprint,
    pub name: String,
    pub leader: bool,
    pub me: bool,
    /// `None` until the acquaintance through the leader has happened.
    pub contact: Option<u32>,
    pub verified: bool,
    /// Nothing from them is shown.
    pub blocked: bool,
}

fn hex(peer: &Fingerprint) -> String {
    peer.iter().take(3).map(|b| format!("{b:02x}")).collect()
}

/// The contact through which we write to this person. There can be two: they restored from the seed, or from a copy that does not
/// know the later one.
fn partner<'a>(all: &'a [Contact], peer: &Fingerprint) -> Option<&'a Contact> {
    let ours = |c: &&Contact| c.peer == Some(*peer) && matches!(c.stage, Stage::Active);
    all.iter().filter(ours).max_by_key(|c| (c.made, c.id))
}

/// A second number that only a group needs, back from a copy and not working yet, while another one works. To begin anew would
/// throw away the session they may hold for the last one.
pub(crate) fn spare(all: &[Contact], c: &Contact) -> bool {
    let works = matches!(c.stage, Stage::Active);
    !works && c.hidden && c.restored && c.peer.is_some_and(|p| partner(all, &p).is_some())
}

/// The same or, if there is none, the one whose session begins anew after a return from a backup: letters wait
/// for it in the queue.
fn reachable<'a>(all: &'a [Contact], peer: &Fingerprint) -> Option<&'a Contact> {
    let back = |c: &&Contact| c.restored && c.peer == Some(*peer);
    partner(all, peer).or_else(|| all.iter().filter(back).max_by_key(|c| (c.made, c.id)))
}

pub(crate) fn everyone(t: &Tx<'_>) -> Result<Vec<Contact>> {
    Ok(t.scan(&m::contacts())?.into_iter().map(|(_, c)| c).collect())
}

/// The contact with all the other numbers of the same person.
pub(crate) fn numbers(t: &Tx<'_>, contact: u32) -> Result<Vec<Contact>> {
    let mut all = everyone(t)?;
    let peer = all.iter().find(|c| c.id == contact).and_then(|c| c.peer);
    all.retain(|c| c.id == contact || c.peer.is_some() && c.peer == peer);
    Ok(all)
}

pub(crate) fn all(t: &Tx<'_>) -> Result<Vec<Group>> {
    Ok(t.scan(&m::groups())?.into_iter().map(|(_, g)| g).collect())
}

pub(crate) fn find(t: &Tx<'_>, group: &GroupId) -> Result<Option<Group>> {
    Ok(all(t)?.into_iter().find(|g| g.group == *group))
}

/// Whether we are in it or about to be.
fn ours(g: &Group) -> bool {
    matches!(g.standing, Standing::Agreed | Standing::Member)
}

/// Those we have invited who are not in the list yet.
pub(crate) fn awaited(g: &Group) -> impl Iterator<Item = &Guest> {
    g.guests.iter().filter(|x| matches!(x.standing, Standing::Invited | Standing::Agreed))
}

/// Whoever has been deleted from the contacts before they came has no name here, and two of them must not look alike.
pub(crate) fn unnamed(peer: &Fingerprint) -> String {
    format!("? {}", hex(peer))
}

impl Client {
    pub fn groups(&self) -> Result<Vec<GroupView>> {
        let me = self.fingerprint();
        // At one moment: a hidden group that comes or is being deleted right now must not be found without its mark.
        let (corners, contacts, groups, blocked) = self.db.view(|v| {
            let contacts = v.scan::<Contact>(&m::contacts())?;
            let blocked = blocked::peers(v.get(m::BLOCKED)?);
            Ok((v.scan(&m::corners())?, contacts, v.scan::<Group>(&m::groups())?, blocked))
        })?;
        let shelf = self.shelf_of(corners);
        let contacts: Vec<_> = contacts.into_iter().map(|(_, c)| c).collect();
        let groups = groups.into_iter().map(|(_, g)| g);
        let (contacts, shelf) = (&contacts, &shelf);
        let shown = |peer: &Fingerprint| {
            let peer = Some(*peer);
            contacts.iter().filter(move |c| c.peer == peer && !c.hidden && !shelf.veiled(c.id))
        };
        // The same person may be there twice, and only one of the two has a name.
        let known = |peer: &Fingerprint| {
            shown(peer).map(|c| &c.name).find(|name| !name.is_empty()).cloned()
        };
        let titled = |peer: &Fingerprint| shown(peer).next().map(|c| self.title(c));
        let member = |peer: Fingerprint, name: &str, leader| {
            // With a hidden person it is as if we are not acquainted yet.
            let active = |c: &&Contact| matches!(c.stage, Stage::Active);
            let open = || {
                let known = shown(&peer).filter(|c| active(c) || c.restored);
                known.max_by_key(|c| (active(c), c.made, c.id))
            };
            let c = reachable(contacts, &peer).filter(|c| !shelf.veiled(c.id)).or_else(open);
            MemberView {
                peer,
                // The person chose the name in the list themselves, and we have already given names to our own.
                name: known(&peer).unwrap_or_else(|| member_name(name)),
                leader,
                me: peer == me,
                contact: c.map(|c| c.id),
                verified: c.is_some_and(|c| c.verified),
                blocked: blocked.contains(&peer),
            }
        };
        let view = |g: Group| GroupView {
            id: g.id,
            pinned: shelf.pinned(g.id),
            // On display with the one it is from, and nothing is said aloud of either.
            hidden: shelf.hidden(g.id) || !from_somebody(&g, contacts, |c| !shelf.hidden(c)),
            leads: g.leader == me,
            standing: g.standing,
            unread: g.unread,
            invited: awaited(&g)
                .map(|x| {
                    let name = titled(&x.peer).unwrap_or_else(|| unnamed(&x.peer));
                    member(x.peer, &name, false)
                })
                .collect(),
            leader: known(&g.leader)
                .or_else(|| Some(member_name(&g.member(&g.leader)?.name)))
                .or_else(|| titled(&g.leader))
                .unwrap_or_default(),
            split: g.split,
            stale: g.heard > g.epoch,
            unsure: g.unsure,
            members: g.members.iter().map(|e| member(e.peer, &e.name, e.leader)).collect(),
            name: g.name,
            me: g.me,
        };
        let seen = |g: &Group| from_somebody(g, contacts, |c| !shelf.veiled(c));
        Ok(groups.filter(|g| g.shown && !shelf.veiled(g.id) && seen(g)).map(view).collect())
    }

    /// The name under which we are already known in groups, or our own from the profile: so as not to type it every time.
    pub fn my_name(&self) -> Result<Option<String>> {
        let (shelf, groups) = (self.shelf()?, self.db.scan::<Group>(&m::groups())?);
        let open = groups.into_iter().rev().map(|(_, g)| g);
        let open = open.filter(|g| g.shown && !waits(g) && !shelf.veiled(g.id));
        let ours = || Ok::<_, ClientError>(self.card()?.name);
        let known = open.map(|g| g.me).find(|name| !name.is_empty());
        Ok(Some(known.map_or_else(ours, Ok)?).filter(|name| !name.is_empty()))
    }

    /// A new group. We run it: the member list changes only from our device.
    pub fn create_group(&self, name: &str, me: &str) -> Result<u32> {
        let (name, me, leader) = (clean_name(name)?, clean_name(me)?, self.fingerprint());
        let id = self.db.write(|t| {
            let mut g = blank(t, group_id(&leader, &random()?), name, leader)?;
            g.members = vec![Entry { peer: leader, leader: true, name: me.clone() }];
            (g.me, g.standing) = (me, Standing::Member);
            publish(t, &mut g)?;
            g.save(t)?;
            Ok::<_, ClientError>(g.id)
        })?;
        self.emit(Event::Contacts);
        Ok(id)
    }

    fn change_group(
        &self,
        id: u32,
        f: impl FnOnce(&mut Tx<'_>, &mut Group, &mut After) -> Result<()>,
    ) -> Result<()> {
        self.change_any_group(id, false, f)
    }

    /// Of the `hidden` ones or of those in sight: see `stands`.
    fn change_any_group(
        &self,
        id: u32,
        hidden: bool,
        f: impl FnOnce(&mut Tx<'_>, &mut Group, &mut After) -> Result<()>,
    ) -> Result<()> {
        let mut after = After::default();
        self.db.write(|t| {
            self.stands(id, hidden)?;
            let g = Group::load(t, id)?.filter(|g| g.shown);
            let mut g = g.ok_or(ClientError::NotFound)?;
            let shelf = self.shelf()?;
            if !hidden && !from_somebody(&g, &everyone(t)?, |c| !shelf.veiled(c)) {
                return Err(ClientError::NotFound);
            }
            f(t, &mut g, &mut after)?;
            Ok::<_, ClientError>(g.save(t)?)
        })?;
        after.events.extend([Event::Contacts, Event::Messages(id)]);
        after.tend = true;
        after.done(self);
        Ok(())
    }

    /// Invites a contact into our group. We do not tell the others about them until they agree.
    pub fn invite_to_group(&self, group: u32, contact: u32) -> Result<()> {
        self.shown(contact)?;
        self.change_group(group, |t, g, after| {
            self.leading(g)?;
            blocked::stop(t, contact)?;
            let epoch = g.epoch;
            // The invitation to somebody restored from a copy waits for them like any letter.
            let c = Contact::load(t, contact)?
                .filter(|c| matches!(c.stage, Stage::Active) || c.restored);
            let peer = c.and_then(|c| c.peer).ok_or(ClientError::NotFound)?;
            let taken = g.guests.iter().filter(|x| x.standing != Standing::Out).count();
            let seat = match g.guests.iter_mut().find(|x| x.peer == peer) {
                // Invite again: they may have lost the database. Their place is the same.
                Some(guest) if guest.standing != Standing::Out => guest.seat,
                _ if taken + 1 >= MAX_MEMBERS => return Err(ClientError::TooLarge),
                old => {
                    // Newer than the farewell in `remind` as well.
                    let least = epoch.max(now_secs()).saturating_add(1);
                    let seat = next_seat(old.as_deref(), least)?;
                    let guest = Guest { peer, seat, standing: Standing::Invited, sent: 0, told: 0 };
                    match old {
                        Some(old) => *old = guest,
                        None => g.guests.push(guest),
                    }
                    seat
                }
            };
            let affair = |i: &Outgoing| i.chat == g.id && kind(i) == Some(AFFAIR);
            after.gone.extend(cancel(self, t, contact, affair)?);
            say(self, t, contact, g, Affair::Invite { seat, name: g.name.clone() })
        })?;
        self.hurry([contact]);
        Ok(())
    }

    /// The leader has looked through the list that came back from a copy: it goes to the members.
    pub fn confirm_group(&self, group: u32) -> Result<()> {
        self.change_group(group, |_, g, _| {
            self.leading(g)?;
            g.unsure = false;
            Ok(())
        })?;
        // Letters written before the copy have been waiting for this.
        outbox::again(&mut self.live());
        self.wake.notify_waiters();
        Ok(())
    }

    pub(crate) fn set_group_timer(&self, group: u32, seconds: u32) -> Result<()> {
        self.change_group(group, |t, g, _| {
            self.leading(g)?;
            set_timer(t, g, seconds)?;
            publish(t, g)?;
            note_timer(t, g, seconds)
        })
    }

    fn leading(&self, g: &Group) -> Result<()> {
        let leads = g.leader == self.fingerprint() && g.standing == Standing::Member;
        if leads { Ok(()) } else { Err(ClientError::NotFound) }
    }

    /// Consent: the leader and the members learn our fingerprint and the name `me`.
    pub fn join_group(&self, group: u32, me: &str) -> Result<()> {
        let me = clean_name(me)?;
        // As it was when the person agreed: everything may hide again before the group is there.
        let shelf = self.shelf()?;
        self.change_group(group, |t, g, _| {
            if g.standing != Standing::Invited {
                return Err(ClientError::NotFound);
            }
            if waits(g) {
                self.hide_with(t, g, &shelf)?;
            }
            // The consent itself will leave from `tend`: it will also repeat it if the leader does not answer for long.
            answered(g);
            (g.me, g.standing) = (me, Standing::Agreed);
            Ok(())
        })
    }

    /// The invitation was in sight only with the hidden chat it came from, and the group stays under the same password.
    fn hide_with(&self, t: &mut Tx<'_>, g: &Group, shelf: &Shelf) -> Result<()> {
        let people = everyone(t)?;
        let mut from = people.iter().filter(|c| may_invite(c, &g.leader));
        if shelf.hidden(g.id) || from.clone().any(|c| !shelf.hidden(c.id)) {
            return Ok(());
        }
        let Some(c) = from.clone().find(|c| !shelf.veiled(c.id)).or_else(|| from.next()) else {
            return Ok(());
        };
        let mark = t.get::<Corner>(&m::corner(c.id))?.and_then(|corner| corner.hidden);
        let corner: Corner = t.get(&m::corner(g.id))?.unwrap_or_default();
        t.put(&m::corner(g.id), &Corner { hidden: mark, ..corner })?;
        let mut live = self.live();
        if live.revealed.contains(&c.id) {
            live.revealed.insert(g.id);
        }
        Ok(())
    }

    /// Declining an invitation or leaving, and for the leader, disbanding the group. What was not yet sent to it will not be
    /// shown to anyone, so it goes no further.
    pub fn leave_group(&self, group: u32) -> Result<()> {
        self.change_group(group, |t, g, after| self.leave(t, g, after))
    }

    fn leave(&self, t: &mut Tx<'_>, g: &mut Group, after: &mut After) -> Result<()> {
        // Already left: the letter about it may still be in the queue.
        if g.standing == Standing::Out {
            return Ok(());
        }
        let told: Vec<_> = if g.leader == self.fingerprint() {
            let epoch = g.epoch;
            let there = g.guests.iter_mut().filter(|x| x.standing != Standing::Out);
            there
                .map(|x| {
                    (x.standing, x.seat) = (Standing::Out, next_seat(Some(x), epoch)?);
                    Ok((x.peer, x.seat))
                })
                .collect::<Result<_>>()?
        } else {
            vec![(g.leader, g.seat)]
        };
        silence(self, t, g.id, None, after)?;
        answered(g);
        let contacts = everyone(t)?;
        for (peer, seat) in &told {
            if let Some(c) = reachable(&contacts, peer) {
                say(self, t, c.id, g, Affair::Leave { seat: *seat })?;
            }
        }
        // Nobody is left to get the list, so there is nothing to confirm.
        (g.standing, g.unsure) = (Standing::Out, false);
        g.coming.clear();
        Ok(())
    }

    /// Removes a member or withdraws an invitation. Everything written before stays with them.
    pub fn remove_member(&self, group: u32, peer: &Fingerprint) -> Result<()> {
        self.change_group(group, |t, g, after| {
            self.leading(g)?;
            let seat = expel(self, t, g, peer, after)?.ok_or(ClientError::NotFound)?;
            match reachable(&everyone(t)?, peer) {
                Some(c) => say(self, t, c.id, g, Affair::Leave { seat }),
                None => Ok(()),
            }
        })
    }

    /// Turns an invitation down. Nothing is left of it, `true`, but a group we have been in stays with all it holds.
    pub fn decline_group(&self, group: u32) -> Result<bool> {
        let fresh = self.db.get::<Group>(&m::group(group))?.is_none_or(|g| g.members.is_empty());
        if fresh {
            self.remove_group(group)?
        } else {
            self.leave_group(group)?
        }
        Ok(fresh)
    }

    /// Removes the group with its messages, and leaves it first.
    pub fn remove_group(&self, group: u32) -> Result<()> {
        self.drop_group(group, false)
    }

    /// Of the `hidden` ones or of those in sight: see `stands`.
    pub(crate) fn drop_group(&self, group: u32, hidden: bool) -> Result<()> {
        self.change_any_group(group, hidden, |t, g, after| {
            blocked::note(self, t, None)?;
            self.leave(t, g, after)?;
            wipe(t, g.id)?;
            // Marks of what has come stay for their time: invited again, we would take a second copy of a letter for a new one.
            // But a letter that came in part has not come, and its parts must not be confirmed any more: we may need them again.
            let mut lost = Vec::new();
            for (key, part) in t.scan::<Partial>(&m::partials(&m::who(g.id, None)))? {
                for (mark, id) in part.marks {
                    t.del(&mark)?;
                    lost.push((key.clone(), id));
                }
                t.del(&key)?;
            }
            let people = if lost.is_empty() { Vec::new() } else { everyone(t)? };
            for mut c in people.into_iter().filter(|c| !c.acks.is_empty()) {
                let Some(peer) = c.peer else { continue };
                let from = m::partials(&m::who(g.id, Some(&t.name(&peer[..])?)));
                lost.iter().filter(|(key, _)| key.starts_with(&from)).for_each(|(_, lost)| {
                    c.acks.retain(|id| id != lost);
                });
                c.save(t)?;
            }
            // Letters that came before the list they wait for.
            for (key, (_, raw)) in t.scan::<(u64, Zeroizing<Vec<u8>>)>(&m::held_all())? {
                let body = Content::decode(&raw).map(|content| content.body);
                if matches!(body, Ok(Wire::Group { group, .. }) if group == g.group) {
                    t.del(&key)?;
                }
            }
            (g.shown, g.unread) = (false, 0);
            (g.name, g.me) = (String::new(), String::new());
            (g.members, g.asks) = (Vec::new(), Vec::new());
            Ok(())
        })
    }

    /// Groups because of which the connection with this person will remain even after the contact is removed.
    pub fn shared_groups(&self, contact: u32) -> Result<Vec<String>> {
        self.shown(contact)?;
        let c: Contact = self.db.get(&m::contact(contact))?.ok_or(ClientError::NotFound)?;
        let (shelf, groups) = (self.shelf()?, self.db.scan::<Group>(&m::groups())?);
        let groups = groups.into_iter().map(|(_, g)| g);
        // A hidden one is not given away here either, and an unanswered invitation, ours or theirs, joins nobody yet.
        let both = |g: &Group| g.standing != Standing::Invited && roster_has(g, &c);
        let stays = |g: &Group| g.standing != Standing::Out && both(g) && !shelf.veiled(g.id);
        Ok(groups.filter(stays).map(|g| g.name).collect())
    }
}

/// The contacts this chat goes on with.
pub(crate) fn people(client: &Client, chat: u32) -> Result<Vec<u32>> {
    let Some(g) = client.db.get::<Group>(&m::group(chat))? else { return Ok(vec![chat]) };
    let all = client.db.scan::<Contact>(&m::contacts())?;
    let all: Vec<_> = all.into_iter().map(|(_, c)| c).collect();
    Ok(g.members.iter().filter_map(|e| Some(partner(&all, &e.peer)?.id)).collect())
}

/// Whether they lead the group or are on its list. While we are only invited, the list is what is left of our former stay.
fn roster_has(g: &Group, c: &Contact) -> bool {
    let listed = |p| g.standing != Standing::Invited && g.member(p).is_some();
    c.peer.as_ref().is_some_and(|p| *p == g.leader || listed(p))
}

/// Whether the group needs this contact: both are in it or soon will be.
fn shares(g: &Group, c: &Contact) -> bool {
    let guest = |x: &Guest| c.peer == Some(x.peer) && x.standing != Standing::Out;
    g.standing != Standing::Out && (roster_has(g, c) || g.guests.iter().any(guest))
}

/// One of the shared groups.
pub(crate) fn shared(t: &Tx<'_>, c: &Contact) -> Result<Option<Group>> {
    Ok(all(t)?.into_iter().find(|g| shares(g, c)))
}

/// The messages of a chat, its attachments and draft.
pub(crate) fn wipe(t: &mut Tx<'_>, chat: u32) -> Result<()> {
    for (_, msg) in t.scan::<Message>(&m::messages(chat))? {
        fading::erase(t, chat, &msg)?;
    }
    // Reactions to letters we do not have.
    for key in t.keys(&m::reactions_in(chat))? {
        t.del(&key)?;
    }
    if let Some(blob) = t.get::<Draft>(&m::draft(chat))?.and_then(|d| d.blob()) {
        files::drop_blob(t, blob)?;
    }
    t.del(&m::timer(chat))?;
    t.del(&m::unasked(chat))?;
    t.del(&m::corner(chat))?;
    Ok(t.del(&m::draft(chat))?)
}

fn blank(t: &mut Tx<'_>, group: GroupId, name: String, leader: Fingerprint) -> Result<Group> {
    Ok(Group {
        id: u32::try_from(t.next(m::CONTACT_COUNTER)?).map_err(|_| ClientError::TooLarge)?,
        group,
        name,
        me: String::new(),
        leader,
        standing: Standing::Invited,
        seat: [0; 16],
        epoch: 0,
        list: Bytes([0; 48]),
        members: Vec::new(),
        heard: 0,
        split: false,
        unread: 0,
        unsure: false,
        shown: true,
        guests: Vec::new(),
        asks: Vec::new(),
        coming: Vec::new(),
        given_ms: 0,
    })
}

fn roster(t: &Tx<'_>, g: &Group) -> Result<Roster> {
    let (group, epoch) = (g.group, g.epoch);
    let timer = t.get::<Timer>(&m::timer(g.id))?.map_or(0, |timer| timer.seconds);
    Ok(Roster { group, epoch, name: g.name.clone(), members: g.members.clone(), timer })
}

/// We restored from a copy: after it the epochs could have moved ahead, and members will not accept a list with a smaller
/// one. The list goes out only after the person has looked through it: whoever was removed after the copy is in it again.
pub(crate) fn overtake(t: &mut Tx<'_>, me: &Fingerprint) -> Result<()> {
    for mut g in all(t)?.into_iter().filter(|g| g.leader == *me && g.standing == Standing::Member) {
        // From the clock: the same copy may come back twice, and the second time must overtake the first.
        g.epoch = g.epoch.max(now_secs()).saturating_add(1 << 16);
        for x in g.guests.iter_mut().filter(|x| x.standing == Standing::Out) {
            x.seat = next_seat(Some(x), g.epoch)?;
        }
        publish(t, &mut g)?;
        // Whoever was only invited may have come, and been removed, since then.
        g.unsure = g.members.len() > 1 || g.guests.iter().any(|x| x.standing != Standing::Out);
        g.save(t)?;
    }
    Ok(())
}

/// In place of the list they have confirmed last: they are being asked anew, see `spread`.
const ASKED: u32 = u32::MAX;

/// A member has come back from a copy or as a new contact: their list may be old, and the group itself may be
/// unknown to them. Whoever is in it already just agrees once more.
pub(crate) fn remind_again(
    client: &Client,
    t: &mut Tx<'_>,
    c: &Contact,
    after: &mut After,
) -> Result<()> {
    let me = client.fingerprint();
    // Their first letter came late, and a session made after this one is in use.
    let contacts = everyone(t)?;
    if c.peer.and_then(|p| partner(&contacts, &p)).is_some_and(|used| used.id != c.id) {
        return Ok(());
    }
    for mut g in all(t)?.into_iter().filter(|g| g.leader == me) {
        let over = !ours(&g);
        let Some(guest) = g.guests.iter_mut().find(|x| Some(x.peer) == c.peer) else { continue };
        if over || guest.standing == Standing::Out {
            // By an old copy they may still be in.
            remind(client, t, c, &g)?;
            continue;
        }
        // The list waits for their answer: one that comes before it is thrown away there and still confirmed.
        (guest.sent, guest.told) = (0, ASKED);
        let seat = guest.seat;
        g.save(t)?;
        // One that waits from before the copy they may have seen already, and nobody answers the same letter twice. Under
        // their former number too: from there it would only move to this one.
        let old = |i: &Outgoing| {
            let invites = matches!(about(i), Some(Affair::Invite { .. }));
            i.chat == g.id && (invites || kind(i) == Some(ROSTER))
        };
        for number in numbers(t, c.id)? {
            after.gone.extend(cancel(client, t, number.id, old)?);
        }
        say(client, t, c.id, &g, Affair::Invite { seat, name: g.name.clone() })?;
    }
    Ok(())
}

/// The question to a member who has come back has run out on its way. It goes again without a time limit, as the list does:
/// their program may not know the group any more.
pub(crate) fn ask_on(client: &Client, t: &mut Tx<'_>, item: &Outgoing) -> Result<()> {
    let Some((group, Affair::Invite { .. })) = affair_of(item) else { return Ok(()) };
    let (Some(g), Some(c)) = (find(t, &group)?, Contact::load(t, item.contact)?) else {
        return Ok(());
    };
    // Or those who are about to be let in.
    let inside = |x: &Guest| matches!(x.standing, Standing::Member | Standing::Agreed);
    let asked = |x: &&Guest| Some(x.peer) == c.peer && inside(x) && x.told == ASKED;
    // Through their last number only, and once: another question may be on its way already.
    let contacts = everyone(t)?;
    let here = |x: &Guest| partner(&contacts, &x.peer).is_some_and(|p| p.id == c.id);
    let asks = |a: &Affair| matches!(a, Affair::Invite { .. });
    if let Some(guest) = g.guests.iter().find(asked).filter(|_| ours(&g))
        && here(guest)
        && !said(client, t, c.id, &g.group, asks)?
    {
        let invite = Affair::Invite { seat: guest.seat, name: g.name.clone() };
        say(client, t, c.id, &g, invite)?;
    }
    Ok(())
}

/// A new epoch of the list. `tend` sends it out.
fn publish(t: &Tx<'_>, g: &mut Group) -> Result<()> {
    // By the clock: a leader who came back from an old copy must not give a number out twice.
    g.epoch = g.epoch.saturating_add(1).max(now_secs());
    g.members.sort_by_key(|e| e.peer);
    g.list = h384(&[&roster(t, g)?.encode()]);
    // For the leader as for the others, a new list settles the difference. Not when somebody has another one with this
    // very number: then one more is due.
    g.split = g.heard == g.epoch;
    Ok(())
}

/// The seat for one more invitation, `old` is the previous one. Its number goes by the clock, as in `publish`, and is
/// not less than that of any list made so far: by this the invited tells which lists are older.
fn next_seat(old: Option<&Guest>, epoch: u32) -> Result<Seat> {
    let number = old.map_or(0, |x| turn(&x.seat)).saturating_add(1).max(now_secs()).max(epoch);
    let mut seat = random::<16>()?;
    if let Some(head) = seat.first_chunk_mut() {
        *head = number.to_be_bytes();
    }
    Ok(seat)
}

/// A group affair to one person.
fn say(client: &Client, t: &mut Tx<'_>, contact: u32, g: &Group, affair: Affair) -> Result<()> {
    let mark = client.mark(g.id)?;
    client.enqueue_as(t, contact, vec![Wire::Affair(g.group, affair)], &mark)
}

/// Whether an affair of this group that `what` picks waits for the contact already.
fn said(
    client: &Client,
    t: &Tx<'_>,
    contact: u32,
    group: &GroupId,
    what: impl Fn(&Affair) -> bool,
) -> Result<bool> {
    let ours = |i: &Outgoing| affair_of(i).is_some_and(|(g, affair)| g == *group && what(&affair));
    Ok(outbox::of(client, t, contact)?.iter().any(|(_, i)| ours(i)))
}

/// Whether our answer about this very seat waits for the leader already.
fn answers(client: &Client, t: &Tx<'_>, leader: u32, g: &Group) -> Result<bool> {
    said(client, t, leader, &g.group, |affair| match affair {
        Affair::Accept { seat, .. } => *seat == g.seat && g.standing != Standing::Out,
        Affair::Leave { seat } => *seat == g.seat && g.standing == Standing::Out,
        _ => false,
    })
}

pub(crate) fn queued(
    client: &Client,
    t: &Tx<'_>,
    contact: u32,
    group: u32,
    what: u8,
) -> Result<bool> {
    let ours = |i: &Outgoing| i.chat == group && kind(i) == Some(what);
    Ok(outbox::of(client, t, contact)?.iter().any(|(_, i)| ours(i)))
}

/// A line in the chat saying that a person appeared or left: the membership does not change silently.
fn note(t: &mut Tx<'_>, group: u32, body: Body, who: &Entry) -> Result<()> {
    let seq = t.next(m::COUNTER)?;
    let from = Some((who.peer, member_name(&who.name)));
    let line = Message { from, ..Message::new(seq, now_ms(), body, None) };
    Ok(t.put(&m::message(group, seq), &line)?)
}

/// The letter timer of the group. `true` means it changed.
fn set_timer(t: &mut Tx<'_>, g: &Group, seconds: u32) -> Result<bool> {
    let new = Timer { number: 0, seconds };
    let old = t.get::<Timer>(&m::timer(g.id))?.map_or(0, |timer| timer.seconds);
    t.put(&m::timer(g.id), &new)?;
    Ok(old != seconds)
}

fn note_timer(t: &mut Tx<'_>, g: &Group, seconds: u32) -> Result<()> {
    let leader = g.member(&g.leader).cloned().ok_or(ClientError::Internal)?;
    note(t, g.id, Body::Timer(seconds), &leader)
}

/// The person's place is freed, there are no more letters for them. `None`: they were not invited at all.
fn expel(
    client: &Client,
    t: &mut Tx<'_>,
    g: &mut Group,
    peer: &Fingerprint,
    after: &mut After,
) -> Result<Option<[u8; 16]>> {
    let guest = g.guests.iter_mut().find(|x| x.peer == *peer && x.standing != Standing::Out);
    let Some(guest) = guest else { return Ok(None) };
    blocked::note(client, t, None)?;
    guest.standing = Standing::Out;
    // A new one: after a return from a copy they may have a seat we no longer know of.
    let seat = next_seat(Some(guest), g.epoch)?;
    guest.seat = seat;
    silence(client, t, g.id, Some(peer), after)?;
    g.coming.retain(|e| e.peer != *peer);
    if let Some(at) = g.members.iter().position(|e| e.peer == *peer) {
        let left = g.members.remove(at);
        publish(t, g)?;
        note(t, g.id, Body::Left, &left)?;
    }
    Ok(Some(seat))
}

/// The letters of this group to a person, or to everyone if none is named, are no longer needed.
fn silence(
    client: &Client,
    t: &mut Tx<'_>,
    group: u32,
    peer: Option<&Fingerprint>,
    after: &mut After,
) -> Result<()> {
    // Those who left the group before it was over still have to hear of that.
    let stays = |i: &Outgoing| peer.is_none() && matches!(about(i), Some(Affair::Leave { .. }));
    for c in everyone(t)?.iter().filter(|c| peer.is_none_or(|p| c.peer == Some(*p))) {
        after.gone.extend(cancel(client, t, c.id, |i| i.chat == group && !stays(i))?);
    }
    for (key, l) in t.scan::<Later>(&m::later_all())? {
        if l.group == group && peer.is_none_or(|p| l.peer == *p) {
            t.del(&key)?;
            unsent(t, group, m::seq_of(&key), |msg| msg.people = msg.people.saturating_sub(1))?;
        }
    }
    Ok(())
}

/// Takes off the counters a letter to a person the queue never got to.
fn unsent(t: &mut Tx<'_>, group: u32, seq: u64, f: impl FnOnce(&mut Message)) -> Result<()> {
    outbox::set_status(t, group, seq, |msg| {
        let parts = parts(&msg.body, true).unwrap_or_default();
        msg.unplaced = msg.unplaced.saturating_sub(parts);
        msg.unacked = msg.unacked.saturating_sub(parts);
        f(msg);
    })?;
    let msg = t.get::<Message>(&m::message(group, seq))?;
    msg.map_or(Ok(()), |msg| settle(t, &msg))
}

/// Perhaps nobody waits for the one-time file of this letter any more.
fn settle(t: &mut Tx<'_>, msg: &Message) -> Result<()> {
    match msg.body {
        Body::Media { blob, once: true, .. } => attachments::settle(t, blob),
        _ => Ok(()),
    }
}

// --- letters ---

/// A message ready to be sent.
enum Load {
    Text(Vec<Wire>),
    File(File),
}

fn load(t: &Tx<'_>, seq: u64, body: &Body, group: bool) -> Result<Load> {
    match body {
        Body::Text(text) => Ok(Load::Text(split_text(text.raw(), group)?)),
        Body::Media { kind, blob, name, .. } => {
            Ok(Load::File(File::new(t, seq, *kind, *blob, name)?))
        }
        Body::Spot(spot) => Ok(Load::Text(vec![Wire::Spot(*spot)])),
        Body::Sticker(sticker) => Ok(Load::Text(vec![Wire::Sticker(sticker.clone())])),
        Body::List(list) => Ok(Load::Text(split_list(&list.lines(), group)?)),
        Body::Joined | Body::Left | Body::Timer(_) | Body::Called(_) | Body::Pinned { .. } => {
            Err(ClientError::Internal)
        }
    }
}

fn parts(body: &Body, group: bool) -> Result<u16> {
    Ok(match body {
        // There are at most MAX_PARTS parts.
        Body::Text(text) => split_text(text.raw(), group)?.len() as u16,
        Body::List(list) => split_list(&list.lines(), group)?.len() as u16,
        _ => 1,
    })
}

/// Puts a letter into the queue for one person: personally or as a group member.
fn address(
    client: &Client,
    t: &mut Tx<'_>,
    load: &Load,
    msg: &Message,
    contact: u32,
    group: Option<&Group>,
) -> Result<()> {
    let chat = group.map_or(contact, |g| g.id);
    let (bodies, upload) = match load {
        Load::Text(parts) => (parts.clone(), None),
        Load::File(file) => {
            let u = file.send(t.next(m::COUNTER)?, contact, chat)?;
            t.put(&m::upload(u.id), &u)?;
            (vec![Wire::Media(m::media_content(&u))], Some(u.id))
        }
    };
    let (fading, group) = (fading::wrap(t, chat, msg.seq)?, inside(group));
    let reply = |body| match (msg.reply, msg.story) {
        (Some(to), _) => Wire::Reply { to, body: Box::new(body) },
        (_, Some(About { id: story, reaction })) => {
            Wire::Answer { story, reaction, body: Box::new(body) }
        }
        _ => body,
    };
    let wrap = |body| group(fading(reply(body)));
    let mark = Mark { chat, message: Some(msg.seq), upload, id: msg.id, time_ms: msg.time_ms };
    client.enqueue_as(t, contact, bodies.into_iter().map(wrap).collect(), &mark)
}

/// A group letter carries the group's name and the list it was sent by.
fn inside(group: Option<&Group>) -> impl Fn(Wire) -> Wire + use<> {
    let head = group.map(|g| (g.group, g.epoch, g.list));
    move |body| match head {
        Some((group, epoch, list)) => Wire::Group { group, epoch, list, body: Box::new(body) },
        None => body,
    }
}

/// Whom a reaction can be sent to now and what to wrap it in.
/// shortcut: whoever we are not acquainted with yet gets no reaction; if needed, use `later`, as for letters.
pub(crate) fn readers(
    client: &Client,
    t: &Tx<'_>,
    chat: u32,
) -> Result<Vec<(u32, impl Fn(Wire) -> Wire + use<>)>> {
    let Some(g) = Group::load(t, chat)? else { return Ok(vec![(chat, inside(None))]) };
    if g.standing != Standing::Member {
        return Err(ClientError::NotFound);
    }
    if g.unsure {
        return Err(ClientError::Unsure);
    }
    let (contacts, me) = (everyone(t)?, client.fingerprint());
    let others = g.members.iter().map(|e| e.peer).filter(|p| *p != me);
    let known = others.filter_map(|p| Some(reachable(&contacts, &p)?.id));
    Ok(known.map(|id| (id, inside(Some(&g)))).collect())
}

/// Writes a message into the chat and puts it into the queue: to a contact or to everyone in a group.
/// Returns those it is time to call.
pub(crate) fn send(
    client: &Client,
    t: &mut Tx<'_>,
    chat: u32,
    seq: u64,
    (to, story): (Option<u64>, Option<About>),
    body: Body,
) -> Result<Vec<u32>> {
    let group = Group::load(t, chat)?;
    let load = load(t, seq, &body, group.is_some())?;
    let parts = parts(&body, group.is_some())?;
    let mark = client.mark(chat)?;
    let me = client.fingerprint();
    let others: Vec<Fingerprint> = match &group {
        Some(g) if g.standing != Standing::Member => return Err(ClientError::NotFound),
        Some(g) if g.unsure => return Err(ClientError::Unsure),
        Some(g) => g.members.iter().map(|e| e.peer).filter(|p| *p != me).collect(),
        None => Vec::new(),
    };
    if group.is_some() && others.is_empty() {
        return Err(ClientError::EmptyGroup);
    }
    // There are at most MAX_MEMBERS members.
    let people = others.len().max(1) as u8;
    let mut msg = Message::new(seq, mark.time_ms, body, Some((parts * u16::from(people), people)));
    (msg.id, msg.tag, msg.story) = (mark.id, letter_tag(&me, &mark.id), story);
    msg.reply = match to.map(|to| reactions::target(t, chat, to)).transpose() {
        // A file may take long to prepare, and a list to write. The letter it answers is gone meanwhile: no reason to lose
        // them.
        Err(ClientError::NotFound) if matches!(msg.body, Body::Media { .. } | Body::List(_)) => {
            None
        }
        found => found?,
    };
    fading::keep(t, chat, &msg, 0)?;
    let Some(g) = &group else {
        if let Some(mut c) = Contact::load(t, chat)?.filter(|c| !c.written) {
            c.written = true;
            c.save(t)?;
        }
        address(client, t, &load, &msg, chat, None)?;
        return Ok(vec![chat]);
    };
    let (contacts, mut calls) = (everyone(t)?, Vec::new());
    for peer in others {
        if let Some(c) = partner(&contacts, &peer) {
            address(client, t, &load, &msg, c.id, group.as_ref())?;
            calls.push(c.id);
        } else {
            // Not acquainted yet: the letter will leave as soon as that happens.
            t.put(&m::later(&t.name(&peer[..])?, seq), &Later { group: g.id, peer })?;
        }
    }
    Ok(calls)
}

/// Whether a letter waits for a list with us. One that was here already does not, whatever list it names: it is a repeat.
pub(crate) fn to_hold(
    client: &Client,
    t: &Tx<'_>,
    c: &Contact,
    Content { id, body, .. }: &Content,
) -> Result<bool> {
    if let Wire::Group { group, .. } = body
        && before(t, c, group, id)?.is_some()
    {
        return Ok(false);
    }
    early(client, t, c, body)
}

/// The letter overtook the list by which it can be understood.
fn early(client: &Client, t: &Tx<'_>, c: &Contact, body: &Wire) -> Result<bool> {
    let (Wire::Group { group, .. } | Wire::Affair(group, _)) = body else { return Ok(false) };
    let Some(g) = find(t, group)? else {
        // We lost the database, and they still count us as a member: we will be invited again, and the letter will be of use.
        // So will an introduction.
        return Ok(match body {
            Wire::Affair(_, Affair::Introduce { .. }) => c.peer.is_some_and(|p| leads(&p, group)),
            Wire::Group { .. } => !leads(&client.fingerprint(), group),
            _ => false,
        });
    };
    let ours = g.leader == client.fingerprint();
    if g.standing == Standing::Out {
        // By a newer list we are in again: a copy made after the parting does not know of the return.
        // The leader introduces only members, so an introduction says the same.
        return Ok(match body {
            Wire::Group { epoch, .. } => !ours && *epoch > g.epoch,
            Wire::Affair(_, Affair::Introduce { .. }) => !ours && c.peer == Some(g.leader),
            _ => false,
        });
    }
    Ok(match body {
        // Until the leader has sent a list, the previous one means nothing after returning to the group.
        Wire::Group { epoch, .. } => {
            let known = c.peer.is_some_and(|p| g.member(&p).is_some());
            // We lead it and came back from a copy made before they agreed: `hold` asks them again, and then they may still
            // wait for the next list.
            let guest = g.guests.iter().find(|x| Some(x.peer) == c.peer);
            // Agreed once more: the list we have is that of the former time.
            g.standing == Standing::Agreed
                || (!known || g.standing != Standing::Member) && *epoch > g.epoch
                || ours
                    && guest
                        .is_some_and(|x| matches!(x.standing, Standing::Invited | Standing::Agreed))
        }
        Wire::Affair(_, Affair::Introduce { peer, .. }) => {
            let from_leader = c.peer == Some(g.leader) && !ours;
            from_leader && (g.member(peer).is_none() || g.standing != Standing::Member)
        }
        _ => false,
    })
}

/// We do not acknowledge a held letter: if the list never comes, the sender will see that the letter was not read. We
/// simply do not store the excess, it will be sent again.
pub(crate) fn hold(
    client: &Client,
    t: &mut Tx<'_>,
    c: &mut Contact,
    content: &Content,
) -> Result<()> {
    let key = m::held_one(c.id, &t.name(&content.id)?);
    if matches!(content.body, Wire::Group { .. }) && blocked::is(t, c.peer.as_ref())? {
        // Kept, it would be shown if they are not blocked any more when the list comes. So would a repeat.
        if let (Wire::Group { group, .. }, Some(peer)) = (&content.body, c.peer)
            && let Some(g) = find(t, group)?
        {
            let who = m::who(g.id, Some(&t.name(&peer.0[..])?));
            t.put(&m::seen(&who, &t.name(&content.id)?), &now_ms())?;
        }
        c.owe(content.id);
        client.live().acks.insert(c.id);
        c.save(t)?;
    // A repeat does not begin its time anew.
    } else if !t.has(&key)? && t.keys(&m::held(c.id))?.len() < MAX_HELD {
        t.put(&key, &(now_ms(), content.encode()?))?;
    }
    match &content.body {
        Wire::Group { group, epoch, .. } if leads(&client.fingerprint(), group) => {
            let Some(mut g) = find(t, group)? else { return Ok(()) };
            // They were let in again after our copy was made: only a number above theirs takes them out.
            let behind = |x: &&mut Guest| {
                Some(x.peer) == c.peer
                    && x.standing == Standing::Out
                    && turn(&x.seat) < *epoch
                    && *epoch < now_secs().saturating_add(MAX_HEARD)
            };
            if let Some(x) = g.guests.iter_mut().find(behind) {
                x.seat = next_seat(Some(x), *epoch)?;
                g.save(t)?;
            }
            remind(client, t, c, &g)
        }
        _ => Ok(()),
    }
}

/// The chat the letter came to, and the name of the sender in it. `None` means it must not be shown.
pub(crate) fn letter(
    client: &Client,
    t: &mut Tx<'_>,
    c: &Contact,
    (group, epoch, list): (&GroupId, u32, Digest),
    after: &mut After,
) -> Result<Option<(u32, (Fingerprint, String))>> {
    let Some(peer) = c.peer else { return Ok(None) };
    let Some(mut g) = find(t, group)? else {
        bury(client, t, c, group)?;
        return Ok(None);
    };
    let member = g.member(&peer).filter(|_| g.standing == Standing::Member);
    let Some(name) = member.map(|e| member_name(&e.name)) else {
        remind(client, t, c, &g)?;
        return Ok(None);
    };
    if blocked::is(t, Some(&peer))? {
        // What they say about the list is not heard either.
        return Ok(Some((g.id, (peer, name))));
    }
    let ahead = now_secs().saturating_add(MAX_HEARD);
    let split = epoch == g.epoch && list != g.list;
    // The leader never gets that far ahead, and the warning would stay for ever.
    let newer = epoch > g.heard && epoch < ahead;
    if newer || split && !g.split {
        g.heard = if newer { epoch } else { g.heard };
        g.split |= split;
        // The leader answers a newer list with one newer still, see `tend`.
        after.tend |= newer || split;
        g.save(t)?;
    }
    Ok(Some((g.id, (peer, name))))
}

/// The same for a letter that was here before we left.
pub(crate) fn before(
    t: &Tx<'_>,
    c: &Contact,
    group: &GroupId,
    id: &[u8; 16],
) -> Result<Option<(u32, (Fingerprint, String))>> {
    let (Some(peer), Some(g)) = (c.peer, find(t, group)?) else { return Ok(None) };
    let Some(who) = place(t, c, group)? else { return Ok(None) };
    let here = t.has(&m::seen(&who, &t.name(id)?))?;
    Ok(here.then(|| (g.id, (peer, String::new()))))
}

/// Where the marks of their letters to this group lie, if we know it.
pub(crate) fn place(t: &Tx<'_>, c: &Contact, group: &GroupId) -> Result<Option<Vec<u8>>> {
    let (Some(peer), Some(g)) = (c.peer, find(t, group)?) else { return Ok(None) };
    Ok(Some(m::who(g.id, Some(&t.name(&peer[..])?))))
}

/// They write without knowing that they were removed or that the group is gone: the earlier letter about it could have
/// expired.
fn remind(client: &Client, t: &mut Tx<'_>, c: &Contact, g: &Group) -> Result<()> {
    // One that is left from before a return from a copy has a former number, and they will not believe it.
    let out = g.guests.iter().find(|x| Some(x.peer) == c.peer && x.standing == Standing::Out);
    let news = |a: &Affair| match a {
        Affair::Invite { .. } => out.is_none(),
        Affair::Leave { seat } => out.is_none_or(|x| x.seat == *seat),
        _ => false,
    };
    if g.leader != client.fingerprint() || said(client, t, c.id, &g.group, news)? {
        return Ok(());
    }
    let affair = match g.guests.iter().find(|x| Some(x.peer) == c.peer) {
        // Perhaps they were invited again after the copy we came back from. The leader looks through the list first.
        Some(x) if x.standing == Standing::Out && !g.unsure => Affair::Leave { seat: x.seat },
        // We came back from a copy made before they agreed, and they will agree again by themselves.
        Some(x) if x.standing == Standing::Invited => {
            Affair::Invite { seat: x.seat, name: g.name.clone() }
        }
        Some(_) => return Ok(()),
        // Or before they were invited at all. Not until the leader has looked through the list, and perhaps invited them.
        None if g.unsure => return Ok(()),
        None => Affair::Leave { seat: next_seat(None, g.epoch)? },
    };
    say(client, t, c.id, g, affair)
}

/// The group was ours, but we lost the database, and there is nobody to run it.
fn bury(client: &Client, t: &mut Tx<'_>, c: &Contact, group: &GroupId) -> Result<()> {
    let over = |a: &Affair| matches!(a, Affair::Leave { .. });
    if leads(&client.fingerprint(), group) && !said(client, t, c.id, group, over)? {
        // There is no telling anymore what place we gave them: this one is not older than any.
        let end = Affair::Leave { seat: [u8::MAX; 16] };
        client.enqueue(t, c.id, vec![Wire::Affair(*group, end)])?;
    }
    Ok(())
}

/// A number out of all bounds would stay the largest for ever: the list could not change any more, and nobody could be
/// invited again.
fn sane(seat: [u8; 16], known: [u8; 16]) -> [u8; 16] {
    if turn(&seat) < now_secs().saturating_add(MAX_AHEAD) { seat } else { known }
}

// --- member list and affairs ---

/// The contact confirmed the whole list of the group.
pub(crate) fn told(t: &mut Tx<'_>, group: u32, contact: u32) -> Result<()> {
    let (Some(mut g), Some(c)) = (Group::load(t, group)?, Contact::load(t, contact)?) else {
        return Ok(());
    };
    if let Some(guest) = g.guests.iter_mut().find(|x| Some(x.peer) == c.peer) {
        guest.told = guest.sent;
        g.save(t)?;
    }
    Ok(())
}

/// A new list from the leader.
pub(crate) fn install(
    client: &Client,
    t: &mut Tx<'_>,
    c: &Contact,
    raw: &[u8],
    after: &mut After,
) -> Result<()> {
    let list = Roster::decode(raw)?;
    let Some(mut g) = find(t, &list.group)?.filter(|g| c.peer == Some(g.leader)) else {
        return Ok(());
    };
    let me = client.fingerprint();
    if g.standing == Standing::Out && g.leader != me && !answers(client, t, c.id, &g)? {
        // The leader never learned that we left.
        return say(client, t, c.id, &g, Affair::Leave { seat: g.seat });
    }
    let leads = |e: &Entry| e.leader == (e.peer == g.leader);
    let there = |p: Fingerprint| list.members.iter().any(|e| e.peer == p);
    // On its way since we were here before: nobody has read our present answer yet.
    let early = g.standing == Standing::Agreed && list.epoch <= turn(&g.seat);
    // Our own group, an old list, a list without us or with someone else's rights.
    if !ours(&g)
        || g.leader == me
        || early
        || list.epoch <= g.epoch
        || !there(me)
        || !there(g.leader)
        || !list.members.iter().all(leads)
    {
        return Ok(());
    }
    let was = g.standing;
    if was == Standing::Member {
        for e in list.members.iter().filter(|e| g.member(&e.peer).is_none()) {
            note(t, g.id, Body::Joined, e)?;
        }
        for e in g.members.iter().filter(|e| !there(e.peer)) {
            note(t, g.id, Body::Left, e)?;
            silence(client, t, g.id, Some(&e.peer), after)?;
        }
    }
    g.asks.retain(|(peer, _)| there(*peer));
    (g.standing, g.split) = (Standing::Member, false);
    // Somebody may have an even newer one.
    g.heard = if g.heard > list.epoch { g.heard } else { 0 };
    (g.epoch, g.list, g.name) = (list.epoch, h384(&[raw]), list.name);
    g.members = list.members;
    let seconds = if list.timer == 0 { 0 } else { list.timer.max(fading::MIN_SECONDS) };
    if set_timer(t, &g, seconds)? && was == Standing::Member {
        note_timer(t, &g, seconds)?;
    }
    blocked::note(client, t, None)?;
    g.save(t)?;
    after.tend = true;
    after.events.extend([Event::Contacts, Event::Messages(g.id)]);
    Ok(())
}

pub(crate) fn affair(
    client: &Client,
    t: &mut Tx<'_>,
    c: &Contact,
    group: &GroupId,
    affair: Affair,
    after: &mut After,
) -> Result<()> {
    let Some(from) = c.peer else { return Ok(()) };
    let me = client.fingerprint();
    let (found, blocked) = (find(t, group)?, blocked::is(t, Some(&from))?);
    let newer = |seat| found.as_ref().is_some_and(|g| turn(&seat) > turn(&g.seat));
    let affair = match affair {
        // It is not to be seen, but the group we were in or had been invited to is over with it.
        Affair::Invite { seat, .. } if blocked && newer(seat) => Affair::Leave { seat },
        affair => affair,
    };
    if let Affair::Invite { seat, name } = affair {
        // The one inviting is not the creator, or this invitation is late: there was a newer one.
        let late = found.as_ref().is_some_and(|g| turn(&seat) <= turn(&g.seat));
        if !leads(&from, group) {
            return Ok(());
        }
        if late {
            // They do not know what we have answered: that letter is on its way, or they came back from an old copy.
            // Our number is not older than theirs.
            let Some(g) = found else { return Ok(()) };
            if answers(client, t, c.id, &g)? {
                return Ok(());
            }
            let seat = g.seat;
            return match g.standing {
                Standing::Agreed | Standing::Member => {
                    say(client, t, c.id, &g, Affair::Accept { seat, name: g.me.clone() })
                }
                Standing::Out => say(client, t, c.id, &g, Affair::Leave { seat }),
                Standing::Invited => Ok(()),
            };
        }
        let waiting = |g: &Group| g.leader == from && g.standing == Standing::Invited;
        let friend = everyone(t)?.iter().any(|x| may_invite(x, &from));
        // Without a list it would wait again, and an invitation from a deleted contact is in nobody's sight. But we have
        // agreed already, and that is said again under the new number.
        let there = |g: &Group| g.standing != Standing::Out && (friend || !g.members.is_empty());
        if let Some(g) = found.as_ref().filter(|g| g.standing == Standing::Agreed && !there(g)) {
            Group { seat, ..g.clone() }.save(t)?;
            after.tend = true;
            return Ok(());
        }
        let known = found.as_ref().is_some_and(there);
        if !known
            && (!friend || blocked || all(t)?.iter().filter(|g| waiting(g)).count() >= MAX_INVITES)
        {
            return Ok(());
        }
        let mut g = match found {
            Some(g) => g,
            None => blank(t, *group, name.clone(), from)?,
        };
        if ours(&g) {
            // We were removed and invited again, and the letter about the removal did not arrive.
            silence(client, t, g.id, None, after)?;
        }
        // Repeating one invitation does not draw attention again.
        g.unread = if known && g.standing == Standing::Invited { g.unread } else { g.unread + 1 };
        (g.seat, g.name, g.standing, g.shown) = (seat, name, Standing::Invited, true);
        g.save(t)?;
        after.events.push(Event::Contacts);
        return Ok(());
    }
    let Some(mut g) = found else {
        return match affair {
            // It has overtaken the invitation it takes back.
            Affair::Leave { seat } if leads(&from, group) => {
                let g = blank(t, *group, String::new(), from)?;
                withdrawn(t, Group { seat: sane(seat, g.seat), ..g })
            }
            _ => bury(client, t, c, group),
        };
    };
    let leads = g.leader == me && g.standing == Standing::Member;
    match affair {
        Affair::Accept { seat, name } if g.leader == me => {
            let known = |x: &&mut Guest| x.peer == from && x.standing != Standing::Out;
            let Some(guest) = g.guests.iter_mut().find(known) else {
                return remind(client, t, c, &g);
            };
            // A newer number is ours too: we came back from a copy made before that invitation.
            let first = guest.standing == Standing::Invited;
            let newer = turn(&seat) > turn(&guest.seat)
                && turn(&seat) < now_secs().saturating_add(MAX_HEARD);
            if guest.seat != seat && !newer {
                return Ok(());
            }
            // They are already in the group, but the list did not reach them: we repeat it to them alone, not bothering the rest.
            // One on its way goes on: they say it again after every restart, and a long list would never come whole. But what
            // went before they had answered was thrown away there.
            if guest.told == ASKED {
                guest.sent = 0;
            }
            guest.told = 0;
            // Later is soon enough for a new list to everybody: they ask again. Theirs goes now.
            if newer && !first && !client.live().may_catch_up(g.id, after) {
                g.save(t)?;
                after.tend = true;
                return Ok(());
            }
            guest.seat = seat;
            if first {
                guest.standing = Standing::Agreed;
            }
            if first || newer {
                // `tend` lets them in.
                g.coming.retain(|e| e.peer != from);
                g.coming.push(Entry { peer: from, leader: false, name });
            }
        }
        Affair::Leave { seat } if leads => {
            // A newer number than ours: we came back from a copy made before that invitation.
            let newer = |x: &&mut Guest| x.peer == from && turn(&seat) >= turn(&x.seat);
            let Some(guest) = g.guests.iter_mut().find(newer) else { return Ok(()) };
            guest.seat = sane(seat, guest.seat);
            expel(client, t, &mut g, &from, after)?;
        }
        Affair::Leave { seat } if from == g.leader && turn(&seat) >= turn(&g.seat) => {
            silence(client, t, g.id, None, after)?;
            let seat = sane(seat, g.seat);
            if waits(&g) {
                // The invitation was withdrawn before we answered, and we were not there before: nothing is left of it.
                withdrawn(t, Group { seat, ..g })?;
                after.events.push(Event::Contacts);
                return Ok(());
            }
            answered(&mut g);
            (g.standing, g.seat) = (Standing::Out, seat);
        }
        Affair::Introduce { peer, invite } if leads => {
            // We introduce only members and only to each other. After a return from a copy nobody is sure who they are: they ask
            // again.
            let both = !g.unsure && g.member(&from).is_some() && g.member(&peer).is_some();
            let Some(to) = partner(&everyone(t)?, &peer).map(|c| c.id) else { return Ok(()) };
            if both && peer != from && peer != me {
                after.gone.extend(cancel(client, t, to, |i| introduces(i, g.id, &from))?);
                say(client, t, to, &g, Affair::Introduce { peer: from, invite })?;
            }
            return Ok(());
        }
        Affair::Introduce { peer, invite } if from == g.leader && ours(&g) => {
            introduced(client, t, &mut g, c.id, &peer, &invite, after)?;
        }
        _ => return Ok(()),
    }
    g.save(t)?;
    after.tend = true;
    after.events.extend([Event::Contacts, Event::Messages(g.id)]);
    Ok(())
}

/// Someone we ourselves did not take into contacts cannot invite us. The same person may have come by another contact.
fn may_invite(x: &Contact, peer: &Fingerprint) -> bool {
    let taken = x.restored || matches!(x.stage, Stage::Active);
    x.peer.as_ref() == Some(peer) && !x.hidden && taken
}

/// We have not answered it, and there is no name in it but that of the one it is from. So it is in sight only while they are,
/// and goes with them.
pub(crate) fn waits(g: &Group) -> bool {
    g.standing == Standing::Invited && g.members.is_empty()
}

/// An invitation that waits is from a contact who is such as `may` says. Of other groups nothing is asked.
pub(crate) fn from_somebody(g: &Group, people: &[Contact], may: impl Fn(u32) -> bool) -> bool {
    !waits(g) || people.iter().any(|c| may_invite(c, &g.leader) && may(c.id))
}

/// The contact is being deleted, and so are the invitations from this person, unless there is another contact of theirs.
pub(crate) fn forget_invitations(t: &mut Tx<'_>, c: &Contact) -> Result<()> {
    let Some(peer) = c.peer else { return Ok(()) };
    if everyone(t)?.iter().any(|x| x.id != c.id && may_invite(x, &peer)) {
        return Ok(());
    }
    for mut g in all(t)?.into_iter().filter(|g| waits(g) && g.leader == peer) {
        // We have been in it before, and the marks of what came then lie under its number.
        if g.epoch > 0 {
            // Acquainted again, they may repeat this very invitation, and nobody has answered it.
            let before = turn(&g.seat).saturating_sub(1);
            if let Some(head) = g.seat.first_chunk_mut() {
                *head = before.to_be_bytes();
            }
            withdrawn(t, g)?;
            continue;
        }
        wipe(t, g.id)?;
        t.del(&m::group(g.id))?;
    }
    Ok(())
}

/// An invitation counts as unread, but there is no letter of it that could be read.
fn answered(g: &mut Group) {
    if g.standing == Standing::Invited {
        g.unread = g.unread.saturating_sub(1);
    }
}

/// Of an invitation that was taken back only its number stays: the invitation itself may still come.
fn withdrawn(t: &mut Tx<'_>, g: Group) -> Result<()> {
    let corner: Option<Corner> = t.get(&m::corner(g.id))?;
    wipe(t, g.id)?;
    // Hidden and invited to again, it must not come out into the open.
    if let Some(corner) = corner {
        t.put(&m::corner(g.id), &corner)?;
    }
    let same = |o: &Group| {
        o.leader == g.leader
            && o.epoch == 0
            && !o.shown
            && o.standing == Standing::Out
            && o.id != g.id
    };
    let old: Vec<u32> = all(t)?.iter().filter(|o| same(o)).map(|o| o.id).collect();
    if old.len() >= MAX_INVITES
        && let Some(oldest) = old.iter().min()
    {
        t.del(&m::group(*oldest))?;
        t.del(&m::corner(*oldest))?;
    }
    Ok(Group { name: String::new(), standing: Standing::Out, shown: false, unread: 0, ..g }
        .save(t)?)
}

// --- acquaintances ---

/// A letter in which the leader, or we to the leader, passes on an acquaintance with this person.
fn introduces(item: &Outgoing, group: u32, peer: &Fingerprint) -> bool {
    let same = matches!(about(item), Some(Affair::Introduce { peer: p, .. }) if p == *peer);
    item.chat == group && same
}

pub(crate) fn introduces_somebody(item: &Outgoing) -> bool {
    matches!(about(item), Some(Affair::Introduce { .. }))
}

fn about(item: &Outgoing) -> Option<Affair> {
    affair_of(item).map(|(_, affair)| affair)
}

fn affair_of(item: &Outgoing) -> Option<(GroupId, Affair)> {
    let Payload::Content { raw, .. } = &item.payload else { return None };
    match Content::decode(raw).ok()?.body {
        Wire::Affair(group, affair) => Some((group, affair)),
        _ => None,
    }
}

/// We start nothing new with this person before this time.
fn set_ask(g: &mut Group, peer: &Fingerprint, at: u64) {
    g.asks.retain(|(p, _)| p != peer);
    g.asks.push((*peer, at));
}

/// A time further away than we ever set was noted by a clock that was ahead: it is over.
fn ask_at(g: &Group, peer: &Fingerprint, now: u64) -> Option<u64> {
    let at = g.asks.iter().find(|(p, _)| p == peer).map(|(_, at)| *at);
    at.map(|at| if at > now + ASK_MS { 0 } else { at })
}

/// Invites a member through the leader `boss`: the one with the smaller fingerprint always invites.
fn introduce(
    client: &Client,
    t: &mut Tx<'_>,
    g: &Group,
    boss: u32,
    peer: &Fingerprint,
    after: &mut After,
) -> Result<Option<u32>> {
    let Some(name) = g.member(peer).map(|e| member_name(&e.name)) else { return Ok(None) };
    let prekey = Prekey::inviter(&client.identity, now_secs())?;
    let (mut c, invite) = client.invited(t, &name, prekey)?;
    (c.hidden, c.peer, c.via) = (true, Some(*peer), Some(g.id));
    c.called = Some(Called { invite: invite.raw(), leaders: vec![boss] });
    c.save(t)?;
    after.gone.extend(cancel(client, t, boss, |i| introduces(i, g.id, peer))?);
    after.reread = true;
    say(client, t, boss, g, Affair::Introduce { peer: *peer, invite: invite.raw() })?;
    Ok(Some(c.id))
}

/// Passes the invitation we have made for `c` on through one more leader.
fn share(
    client: &Client,
    t: &mut Tx<'_>,
    g: &Group,
    boss: u32,
    mut c: Contact,
    after: &mut After,
) -> Result<()> {
    let (Some(peer), Some(called)) = (c.peer, &mut c.called) else { return Ok(()) };
    if !called.leaders.contains(&boss) {
        called.leaders.push(boss);
    }
    let invite = called.invite.clone();
    c.save(t)?;
    after.gone.extend(cancel(client, t, boss, |i| introduces(i, g.id, &peer))?);
    say(client, t, boss, g, Affair::Introduce { peer, invite })
}

/// Unfinished acquaintances with this person through the group. More than one if they ask anew after our last step.
fn unfinished(all: &[Contact], peer: Fingerprint) -> impl Iterator<Item = &Contact> {
    let open = |c: &&Contact| c.hidden && !c.restored && !matches!(c.stage, Stage::Active);
    all.iter().filter(open).filter(move |c| c.peer == Some(peer))
}

/// The one that can still be passed on to another leader comes first: after our last step an invitation cannot.
fn pending<'a>(all: &'a [Contact], peer: &Fingerprint) -> Option<&'a Contact> {
    unfinished(all, *peer).max_by_key(|c| (!expired(c), c.called.is_some(), c.id))
}

/// Our last step has gone: they may already write to this contact.
fn stepped(c: &Contact) -> bool {
    matches!(c.stage, Stage::Invited { answered: Some(_), .. })
}

/// The leader passed on a member's request for an acquaintance or their invitation.
fn introduced(
    client: &Client,
    t: &mut Tx<'_>,
    g: &mut Group,
    boss: u32,
    peer: &Fingerprint,
    invite: &[u8],
    after: &mut After,
) -> Result<()> {
    let (me, now) = (client.fingerprint(), now_ms());
    let Some(name) = g.member(peer).map(|e| member_name(&e.name)) else { return Ok(()) };
    let contacts = everyone(t)?;
    // Their request may have been under way for hours, and the one before it has been answered meanwhile.
    let old: Vec<u32> =
        unfinished(&contacts, *peer).filter(|c| !stepped(c)).map(|c| c.id).collect();
    // They may ask through another group too, and the second invitation would make the first one void.
    let asked = |t: &Tx<'_>, g: &Group| {
        let of = |g: &Group| ask_at(g, peer, now).is_some_and(|at| at > now);
        Ok::<_, ClientError>(of(g) || all(t)?.iter().any(of))
    };
    if invite.is_empty() {
        if me >= *peer || asked(t, g)? {
            return Ok(());
        }
        set_ask(g, peer, now + ASK_MS);
        // The one on its way is as good, and another would make it void at the other leaders.
        let open = unfinished(&contacts, *peer).find(|c| !expired(c) && c.called.is_some());
        if let Some(c) = open {
            return share(client, t, g, boss, c.clone(), after);
        }
        client.erase(t, &old, after)?;
        introduce(client, t, g, boss, peer, after)?;
        after.tend = true;
        return Ok(());
    }
    let Ok(invite) = Invite::read(invite, today()) else { return Ok(()) };
    // The leader cannot pass off anyone else as a member: the handshake will check the fingerprint too.
    if invite.inviter != *peer || *peer >= me {
        return Ok(());
    }
    // A new acquaintance in place of a completed one is needed by someone who lost the database, and that does not happen
    // often. An unfinished one we always replace: they have most likely forgotten the earlier invitation already.
    if partner(&contacts, peer).is_some() && asked(t, g)? {
        return Ok(());
    }
    set_ask(g, peer, now + ASK_MS);
    let mut c = client.joined(t, &invite, &name)?;
    if matches!(c.stage, Stage::Joining { .. }) && c.via.is_none() {
        client.erase(t, &old, after)?;
        (c.hidden, c.via) = (true, Some(g.id));
        c.save(t)?;
    }
    client.live().recheck = true;
    after.reread = true;
    Ok(())
}

/// Puts the groups in order: who has not received the list, whom it is time to get acquainted with, whom to give held
/// letters, which contacts are no longer needed. Called after every change and once an hour: an extra call changes nothing.
pub(crate) fn tend(client: &Client) -> Result<()> {
    while tend_once(client)? {}
    Ok(())
}

/// `true`: letters that had been held have changed something.
fn tend_once(client: &Client) -> Result<bool> {
    let mut after = After::default();
    let held = client.db.write(|t| {
        // At the start: another one that fails sets it again, whether it is before this or comes after.
        client.live().untended = false;
        let contacts = everyone(t)?;
        let (me, now) = (client.fingerprint(), now_ms());
        // This first: `spread` below puts back the lists cancelled here.
        catch_up(client, t, &contacts, now, &mut after)?;
        let (mut needed, mut fresh) = (HashSet::new(), HashMap::new());
        for mut g in all(t)?.into_iter().filter(|g| g.standing != Standing::Out) {
            needed.insert(g.leader);
            if g.standing != Standing::Invited {
                needed.extend(g.members.iter().map(|e| e.peer));
            }
            needed.extend(g.guests.iter().filter(|x| x.standing != Standing::Out).map(|x| x.peer));
            if g.leader == me {
                if (g.heard > g.epoch || g.split) && client.live().may_catch_up(g.id, &mut after) {
                    // We came back from an old copy, and somebody has a list we no longer know of, or another one with
                    // the same number.
                    g.epoch = g.epoch.max(g.heard);
                    publish(t, &mut g)?;
                    after.events.push(Event::Contacts);
                }
                if !g.coming.is_empty() {
                    if let_in(client, t, &mut g, now)? {
                        after.events.extend([Event::Contacts, Event::Messages(g.id)]);
                    } else {
                        client.coming.notify_one();
                    }
                }
                spread(client, t, &mut g, &contacts, &mut after)?;
                g.save(t)?;
                continue;
            }
            let Some(boss) = partner(&contacts, &g.leader).map(|c| c.id) else { continue };
            if g.standing == Standing::Agreed && !answers(client, t, boss, &g)? {
                let accept = Affair::Accept { seat: g.seat, name: g.me.clone() };
                say(client, t, boss, &g, accept)?;
            }
            // Invited again, and the person has not agreed yet: the earlier members must not learn about them.
            let joined = g.standing == Standing::Member;
            let strangers = g.members.iter().map(|e| e.peer).filter(|p| *p != me && *p != g.leader);
            let strangers = strangers.filter(|_| joined);
            for peer in strangers.collect::<Vec<_>>() {
                let back = |c: &Contact| c.restored && c.peer == Some(peer);
                if partner(&contacts, &peer).is_some() || contacts.iter().any(back) {
                    continue;
                }
                let old = pending(&contacts, &peer);
                let open = old.filter(|c| !expired(c)).map(|c| c.id);
                if let Some(id) = open.or_else(|| fresh.get(&peer).copied()) {
                    // One invitation, however many groups we share: a second one would make it void. It goes through
                    // every leader, whenever their lists come: one of them may be away for long.
                    let new = |c: &Contact| {
                        c.called.as_ref().is_some_and(|now| !now.leaders.contains(&boss))
                    };
                    if let Some(c) = Contact::load(t, id)?.filter(new) {
                        share(client, t, &g, boss, c, &mut after)?;
                    }
                    continue;
                }
                if me < peer {
                    client.erase(t, old.map(|c| c.id).as_slice(), &mut after)?;
                    if let Some(id) = introduce(client, t, &g, boss, &peer, &mut after)? {
                        fresh.insert(peer, id);
                    }
                } else if let Some(at) = ask_at(&g, &peer, now) {
                    if at <= now {
                        set_ask(&mut g, &peer, now + ASK_MS);
                        let invite = Zeroizing::new(Vec::new());
                        say(client, t, boss, &g, Affair::Introduce { peer, invite })?;
                    }
                } else {
                    // The invitation is most likely already on the way.
                    set_ask(&mut g, &peer, now + HOUR_MS);
                }
            }
            g.save(t)?;
        }
        retire(client, t, &everyone(t)?, &needed, &mut after)?;
        Ok::<_, ClientError>(t.keys(&m::held_all())?)
    });
    let held = held.inspect_err(|_| {
        client.live().untended = true;
        client.coming.notify_one();
    })?;
    after.done(client);
    // The new list could explain letters that were waiting for it. What is not understood stays.
    let mut more = false;
    for key in held {
        more |= inbox::again(client, &key).unwrap_or(false);
    }
    Ok(more)
}

/// How long it is too early for the next list of a big group. Not at all if the clock has been put back.
fn wait(client: &Client, g: &Group, now: u64) -> Duration {
    let since = now.checked_sub(g.given_ms).map(Duration::from_millis);
    since.map_or(Duration::ZERO, |since| (client.options.pause * ROUND).saturating_sub(since))
}

/// Lets in everybody who has agreed, with one list for all of them. `false`: it is too early for the next one.
fn let_in(client: &Client, t: &mut Tx<'_>, g: &mut Group, now: u64) -> Result<bool> {
    // Somebody who was in already has come back from a copy: without a new list they hear nobody.
    let back = g.coming.iter().any(|e| g.member(&e.peer).is_some());
    if !wait(client, g, now).is_zero() && g.members.len() >= CROWD && !back {
        return Ok(false);
    }
    for new in std::mem::take(&mut g.coming) {
        let Some(guest) = g.guests.iter_mut().find(|x| x.peer == new.peer) else { continue };
        g.epoch = g.epoch.max(turn(&guest.seat));
        if std::mem::replace(&mut guest.standing, Standing::Member) != Standing::Member {
            note(t, g.id, Body::Joined, &new)?;
        }
        // They may have come back under another name.
        g.members.retain(|e| e.peer != new.peer);
        g.members.push(new);
    }
    g.given_ms = now;
    publish(t, g)?;
    Ok(true)
}

/// Comes back to those who wait to be let in, and to what the disk has refused.
pub(crate) async fn run(client: &Client) {
    loop {
        let mut tried = false;
        // Every group has a time of its own, and the nearest may have begun to wait just now.
        while let Some(wait) = nearest(client) {
            tried &= wait.is_zero();
            if wait.is_zero() && !tried {
                tried = true;
                let _ = tend(client);
                continue;
            }
            // Tried in vain: not again at once.
            let wait = if tried { client.options.pause * 4 } else { wait };
            tokio::select! {
                () = client.coming.notified() => {}
                () = tokio::time::sleep(wait) => tried = false,
            }
        }
        client.coming.notified().await;
    }
}

fn nearest(client: &Client) -> Option<Duration> {
    if client.live().untended {
        return Some(Duration::ZERO);
    }
    // Not read now: whether somebody waits has to be looked at again.
    let Ok(groups) = client.db.scan::<Group>(&m::groups()) else { return Some(Duration::ZERO) };
    let groups = groups.into_iter();
    groups.filter(|(_, g)| !g.coming.is_empty()).map(|(_, g)| wait(client, &g, now_ms())).min()
}

/// The list to everyone who has not confirmed it: whoever has the old one writes to removed people too.
fn spread(
    client: &Client,
    t: &mut Tx<'_>,
    g: &mut Group,
    contacts: &[Contact],
    after: &mut After,
) -> Result<()> {
    if g.unsure {
        return Ok(());
    }
    let (list, id, epoch) = (roster(t, g)?.parts()?, g.id, g.epoch);
    let old = |x: &Guest| x.told < epoch || x.told == ASKED;
    for guest in g.guests.iter_mut().filter(|x| x.standing == Standing::Member && old(x)) {
        let Some(c) = partner(contacts, &guest.peer) else { continue };
        // The question may run out on its way, or their answer may be refused, and they do not repeat it.
        let asks = |a: &Affair| matches!(a, Affair::Invite { .. });
        if guest.told == ASKED && said(client, t, c.id, &g.group, asks)? {
            continue;
        }
        if guest.sent == epoch && queued(client, t, c.id, id, ROSTER)? {
            continue;
        }
        let old = |i: &Outgoing| i.chat == id && kind(i) == Some(ROSTER);
        after.gone.extend(cancel(client, t, c.id, old)?);
        client.enqueue_as(t, c.id, list.clone(), &client.mark(id)?)?;
        guest.sent = epoch;
    }
    Ok(())
}

/// Gives letters to those we have at last got acquainted with, and moves them if the contact changed.
fn catch_up(
    client: &Client,
    t: &mut Tx<'_>,
    contacts: &[Contact],
    now: u64,
    after: &mut After,
) -> Result<()> {
    for (key, Later { group: chat, peer }) in t.scan::<Later>(&m::later_all())? {
        let seq = m::seq_of(&key);
        let msg = t.get::<Message>(&m::message(chat, seq))?;
        let there = |g: &Group| g.standing == Standing::Member && g.member(&peer).is_some();
        let g = Group::load(t, chat)?.filter(there);
        let (Some(msg), Some(g)) = (&msg, g) else {
            t.del(&key)?;
            msg.map_or(Ok(()), |msg| settle(t, &msg))?;
            continue;
        };
        // A one-time file does not come back from a backup.
        let load = match load(t, msg.seq, &msg.body, true) {
            Ok(load) if now.saturating_sub(msg.time_ms) <= GIVE_UP_MS => load,
            Ok(_) | Err(ClientError::NotFound) => {
                t.del(&key)?;
                unsent(t, chat, seq, |msg| msg.missed = msg.missed.saturating_add(1))?;
                after.events.extend([Event::Messages(chat), Event::Status]);
                continue;
            }
            Err(e) => return Err(e),
        };
        if let Some(c) = partner(contacts, &peer).filter(|_| !g.unsure) {
            t.del(&key)?;
            address(client, t, &load, msg, c.id, Some(&g))?;
        }
    }
    // One restored from a copy as well: its session may never begin if they have come as a new contact.
    for c in contacts.iter().filter(|c| c.restored || matches!(c.stage, Stage::Active)) {
        let new = c.peer.and_then(|p| partner(contacts, &p)).map_or(c.id, |new| new.id);
        if new == c.id {
            continue;
        }
        hand_over(client, t, c.id, new, after)?;
    }
    Ok(())
}

/// Group letters not acknowledged by the previous contact go to the present one again and whole: the person could have
/// lost the previous key together with the parts already received.
fn hand_over(client: &Client, t: &mut Tx<'_>, old: u32, new: u32, after: &mut After) -> Result<()> {
    let mut moved = HashSet::new();
    for (_, item) in outbox::of(client, t, old)?.into_iter().filter(|(_, i)| i.chat != old) {
        let Payload::Content { raw, .. } = &item.payload else { continue };
        let Some(seq) = item.message else {
            let Content { id, time_ms, body } = Content::decode(raw)?;
            match body {
                // `spread` will repeat the list.
                Wire::Affair(..) => {
                    client.enqueue_as(t, new, vec![body], &client.mark(item.chat)?)?;
                }
                // A reaction, perhaps one that takes the former away. The same name: it may have come already.
                Wire::Group { .. } => {
                    let mark = Mark { chat: item.chat, message: None, upload: None, id, time_ms };
                    client.enqueue_as(t, new, vec![body], &mark)?;
                }
                _ => {}
            }
            continue;
        };
        if !moved.insert(seq) {
            continue;
        }
        let msg = t.get::<Message>(&m::message(item.chat, seq))?;
        let (Some(mut msg), Some(g)) = (msg, Group::load(t, item.chat)?) else { continue };
        // The previous records are taken off the counters right away, these will take their place.
        let parts = parts(&msg.body, true)?;
        (msg.unplaced, msg.unacked) = (msg.unplaced + parts, msg.unacked + parts);
        msg.people += 1;
        t.put(&m::message(g.id, seq), &msg)?;
        address(client, t, &load(t, msg.seq, &msg.body, true)?, &msg, new, Some(&g))?;
        outbox::heard(client, t, new, item.sealed_ms, |i| i.message == Some(seq))?;
    }
    after.gone.extend(cancel(client, t, old, |i| i.chat != old)?);
    // Nobody is waiting for chunks of a new attachment yet.
    after.reread = true;
    Ok(())
}

/// The other side came back from a copy, and the parts of a long letter it had confirmed after the copy are lost
/// there. Such letters go again whole.
pub(crate) fn whole_again(
    client: &Client,
    t: &mut Tx<'_>,
    contact: u32,
    after: &mut After,
) -> Result<()> {
    let mut left: HashMap<(u32, u64), u16> = HashMap::new();
    for (_, item) in outbox::of(client, t, contact)? {
        if let Some(seq) = item.message {
            *left.entry((item.chat, seq)).or_default() += 1;
        }
    }
    for ((chat, seq), left) in left {
        let (key, group) = (m::message(chat, seq), Group::load(t, chat)?);
        let Some(msg) = t.get::<Message>(&key)? else { continue };
        let parts = parts(&msg.body, group.is_some())?;
        if left >= parts {
            continue;
        }
        // First the new ones into the counters: without anybody left the letter would count as failed.
        let more = Message {
            unplaced: msg.unplaced + parts,
            unacked: msg.unacked + parts,
            people: msg.people + 1,
            ..msg
        };
        t.put(&key, &more)?;
        after
            .gone
            .extend(cancel(client, t, contact, |i| i.chat == chat && i.message == Some(seq))?);
        let Some(msg) = t.get::<Message>(&key)? else { continue };
        address(
            client,
            t,
            &load(t, seq, &msg.body, group.is_some())?,
            &msg,
            contact,
            group.as_ref(),
        )?;
    }
    Ok(())
}

/// Removes contacts that were needed only by groups. They know our address, so we move, but no more than once a day: each
/// move is a letter to all the others.
fn retire(
    client: &Client,
    t: &mut Tx<'_>,
    contacts: &[Contact],
    needed: &HashSet<Fingerprint>,
    after: &mut After,
) -> Result<()> {
    let settled = client.moved(t)? < today();
    let coming = t.scan::<Download>(&m::downloads())?;
    let mut idle = Vec::new();
    for c in contacts.iter().filter(|c| c.hidden) {
        // Whoever has got our last step may already write to this one: of two sessions made at the same time each side may
        // hold another one for the last.
        let active = stepped(c) || matches!(c.stage, Stage::Active);
        let newer = |x: &&Contact| {
            x.peer == c.peer && (x.made, x.id) > (c.made, c.id) && matches!(x.stage, Stage::Active)
        };
        let late = contacts.iter().filter(newer).count() < if active { TWINS } else { 1 };
        // See `spare`: this one does not knock again. Without our last step they have nothing to write to it with.
        let waited = !stepped(c) || today() > c.created_day + PROOF_DAYS;
        let over = expired(c) || spare(contacts, c) && waited;
        let wanted = c.peer.is_some_and(|p| needed.contains(&p)) && late && !over;
        let news = outbox::of(client, t, c.id)?.iter().any(|(_, i)| kind(i) == Some(AFFAIR));
        // A file of a group that we have left: nobody else would bring it. One that is put off, as long as they keep it.
        let kept = |d: &Download| now_ms().saturating_sub(d.created_ms) <= GIVE_UP_MS;
        let file = coming.iter().any(|(_, d)| d.contact == c.id && d.chat != c.id && kept(d));
        if !wanted && !news && !file && (settled || !active && !c.restored) {
            idle.push(c.id);
        }
    }
    if !idle.is_empty() {
        client.erase(t, &idle, after)?;
        after.renew = true;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
