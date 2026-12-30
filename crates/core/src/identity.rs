//! §2: seed, identity keys, fingerprint, safety code.

use std::fmt::Write;

use bip39::{Language, Mnemonic};
use msgr_net::crypto::{Digest, IDPK, Key, Signer, h384, h512, random};
use zeroize::Zeroizing;

use crate::{Error, Result};

pub type Fingerprint = Digest;

pub struct Seed(Key);

impl Seed {
    pub fn generate() -> Result<Self> {
        Ok(Self(Zeroizing::new(random()?)))
    }

    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    pub fn words(&self) -> Result<Zeroizing<String>> {
        let m =
            Mnemonic::from_entropy_in(Language::English, &self.0[..]).map_err(|_| Error::Format)?;
        // Room for all of it at once: a string that grows leaves its beginnings in memory.
        let mut out = Zeroizing::new(String::with_capacity(24 * 9));
        write!(out, "{m}").map_err(|_| Error::Format)?;
        Ok(out)
    }

    /// Case and extra spaces do not matter; the checksum catches typos.
    pub fn from_words(words: &str) -> Result<Self> {
        // Every intermediate string is a secret, so both are wiped.
        let list: Vec<&str> = words.split_whitespace().collect();
        let text = Zeroizing::new(list.join(" "));
        let text = Zeroizing::new(text.to_lowercase());
        let m =
            Mnemonic::parse_in_normalized(Language::English, &text).map_err(|_| Error::Format)?;
        let entropy = Zeroizing::new(m.to_entropy());
        // 12 words would give 128 bits: too little against a quantum search.
        let bytes: &[u8; 32] = entropy.as_slice().try_into().map_err(|_| Error::Format)?;
        Ok(Self::from_bytes(*bytes))
    }
}

pub struct Identity {
    signer: Signer,
    fp: Fingerprint,
}

impl Identity {
    pub fn from_seed(seed: &Seed) -> Result<Self> {
        let signer = Signer::derive(&seed.0, "msgr/v1/id")?;
        let fp = fingerprint(signer.public());
        Ok(Self { signer, fp })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.fp
    }

    pub fn public(&self) -> &[u8; IDPK] {
        self.signer.public()
    }

    pub(crate) fn sign(&self, ctx: &str, msg: &[u8]) -> Result<Vec<u8>> {
        self.signer.sign(ctx, msg)
    }
}

pub fn fingerprint(public: &[u8; IDPK]) -> Fingerprint {
    h384(&[b"msgr/v1/identity", public])
}

/// 12 groups of 5 digits, the same for both sides of a conversation.
pub fn safety_code(a: &Fingerprint, b: &Fingerprint) -> String {
    let h = h512(&[b"msgr/v1/safety", &a.min(b)[..], &a.max(b)[..]]);
    let groups: Vec<String> = h
        .as_chunks::<5>()
        .0
        .iter()
        .take(12)
        .map(|c| format!("{:05}", c.iter().fold(0u64, |n, b| n << 8 | u64::from(*b)) % 100_000))
        .collect();
    groups.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_round_trip() {
        let seed = Seed::generate().unwrap();
        let words = seed.words().unwrap();
        assert_eq!(words.split(' ').count(), 24);
        let messy = format!("  {}\n", words.to_uppercase().replace(' ', "  "));
        assert_eq!(Seed::from_words(&messy).unwrap().as_bytes(), seed.as_bytes());
    }

    /// The official BIP-39 vector (trezor/python-mnemonic, vectors.json).
    #[test]
    fn bip39_vector() {
        let words = "hamster diagram private dutch cause delay private meat slide toddler razor book \
                     happy fancy gospel tennis maple dilemma loan word shrug inflict delay length";
        let hex = "68a79eaca2324873eacc50cb9c6eca8cc68ea5d936f98787c60c7ebc74e6ce7c";
        let seed = Seed::from_words(words).unwrap();
        let got: String = seed.as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(got, hex);
    }

    #[test]
    fn bad_words_are_rejected() {
        let twelve = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        assert!(Seed::from_words(twelve).is_err());
        let bad_sum = ["abandon"; 24].join(" ");
        assert!(Seed::from_words(&bad_sum).is_err());
        assert!(Seed::from_words("").is_err());
    }

    #[test]
    fn same_seed_same_identity_and_code() {
        let id = |b| Identity::from_seed(&Seed::from_bytes([b; 32])).unwrap().fingerprint();
        assert_eq!(id(1), id(1));
        assert_ne!(id(1), id(2));
        let code = safety_code(&id(1), &id(2));
        assert_eq!(code, safety_code(&id(2), &id(1)));
        assert_ne!(code, safety_code(&id(1), &id(3)));
        assert_eq!(code.len(), 12 * 5 + 11);
    }
}
