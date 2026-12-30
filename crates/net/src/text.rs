//! Strings that people send to each other: an invitation and a pass to a mailbox.

use base64::Engine;
use base64::prelude::BASE64_URL_SAFE_NO_PAD;
use zeroize::Zeroizing;

use crate::crypto::short_hash;
use crate::{Error, Result};

const MAX_LINK: usize = 8192;

/// `prefix | base64url(data | first 4 bytes of SHA-384)`.
pub fn encode_link(prefix: &str, data: Zeroizing<Vec<u8>>) -> Zeroizing<String> {
    let sum: [u8; 4] = short_hash(&[&data]);
    // At once of the full size, both of them: a buffer that grows leaves copies behind.
    let raw = Zeroizing::new([&data[..], &sum].concat());
    let mut link = Zeroizing::new(String::with_capacity(prefix.len() + raw.len() * 4 / 3 + 4));
    link.push_str(prefix);
    BASE64_URL_SAFE_NO_PAD.encode_string(&raw, &mut link);
    link
}

pub fn decode_link(prefix: &str, text: &str) -> Result<Zeroizing<Vec<u8>>> {
    // Messengers and mail like to wrap long lines.
    let text: Zeroizing<String> =
        Zeroizing::new(text.chars().filter(|c| !c.is_whitespace()).take(MAX_LINK + 1).collect());
    if text.len() > MAX_LINK {
        return Err(Error::Limit);
    }
    let body = text.strip_prefix(prefix).ok_or(Error::Format)?;
    let mut raw = Zeroizing::new(BASE64_URL_SAFE_NO_PAD.decode(body).map_err(|_| Error::Format)?);
    let (data, sum) = raw.split_last_chunk::<4>().ok_or(Error::Format)?;
    if short_hash(&[data]) != *sum {
        return Err(Error::Format);
    }
    let len = data.len();
    raw.truncate(len);
    Ok(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typos_are_noticed_and_line_breaks_forgiven() {
        let link = encode_link("msgr:", Zeroizing::new(vec![9; 90]));
        assert_eq!(*decode_link("msgr:", &link).unwrap(), [9; 90]);
        let (a, b) = link.split_at(40);
        assert_eq!(*decode_link("msgr:", &format!(" {a}\n{b} ")).unwrap(), [9; 90]);
        assert!(decode_link("msgr:", &link[..link.len() - 1]).is_err());
        assert!(decode_link("msgr:", &link.replacen('C', "D", 1)).is_err());
        assert!(decode_link("other:", &link).is_err());
        assert!(decode_link("msgr:", &"a".repeat(100_000)).is_err());
    }
}
