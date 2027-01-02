//! §9.8: stickers. Ours are pictures of the program itself, and a letter only names one. Anybody else's is a file of the strict
//! form of `msgr-pack`. It is checked before it is sent, when it has come and before it is drawn.

use msgr_pack::{Player, Shape, WEIGHTS, check};

use crate::client::{Client, ClientError, Event, Result};
use crate::content::is_emoji;
use crate::model::{self as m, Body, Kind, MessageStatus, Sticker};

impl Client {
    pub(crate) fn is_sticker(&self, blob: u64, said: Shape) -> Result<bool> {
        let size = self.db.get::<crate::files::Blob>(&m::blob(blob))?.map_or(0, |b| b.size);
        // Not even read if it is of another size.
        Ok(WEIGHTS.contains(&(size as usize))
            && check(&self.read_file(blob, 0, size)?) == Some(said))
    }

    /// Sends a sticker of the program, in answer to the letter `to` if there is one.
    pub fn send_sticker(&self, chat: u32, to: Option<u64>, sticker: Sticker) -> Result<()> {
        if !is_emoji(&sticker.emoji) {
            return Err(ClientError::BadInput);
        }
        self.post(chat, to, |_, _| Ok(Body::Sticker(sticker)))
    }

    /// Opens somebody's sticker to be drawn. One that turns out to be something else is erased, and the letter says so.
    /// Takes a while the first time: not for the thread that draws.
    pub fn sticker(&self, chat: u32, seq: u64) -> Result<Player> {
        let (blob, shape) = self.sticker_in(chat, seq)?;
        let raw = self.media(blob)?.ok_or(ClientError::NotFound)?;
        let known = self.live().proved.contains(&blob);
        if let Some(player) = Player::open(raw, shape, known) {
            self.live().proved.insert(blob);
            return Ok(player);
        }
        self.spoiled(chat, seq, blob)?;
        Err(ClientError::BadInput)
    }

    /// The file is not what the letter says: it is erased, and the letter shows that.
    pub(crate) fn spoiled(&self, chat: u32, seq: u64, blob: u64) -> Result<()> {
        self.db.write(|t| {
            crate::files::drop_blob(t, blob)?;
            crate::outbox::set_status(t, chat, seq, |msg| {
                msg.status = MessageStatus::Failed;
                if let Body::Media { ready, .. } = &mut msg.body {
                    *ready = false;
                }
            })
        })?;
        self.emit(Event::Messages(chat));
        Ok(())
    }

    /// Somebody's sticker as a file.
    pub(crate) fn sticker_file(&self, chat: u32, seq: u64) -> Result<(Vec<u8>, Shape)> {
        let (blob, shape) = self.sticker_in(chat, seq)?;
        Ok((self.media(blob)?.ok_or(ClientError::NotFound)?, shape))
    }

    fn sticker_in(&self, chat: u32, seq: u64) -> Result<(u64, Shape)> {
        let msg = self.letters(chat, [seq])?.pop().ok_or(ClientError::NotFound)?;
        let Body::Media { kind: Kind::Sticker { width, height, ms }, blob, ready: true, .. } =
            msg.body
        else {
            return Err(ClientError::NotFound);
        };
        Ok((blob, Shape { width, height, ms }))
    }
}

#[cfg(test)]
mod tests;
