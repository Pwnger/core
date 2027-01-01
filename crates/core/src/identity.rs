//! §2: seed, identity keys, fingerprint, safety code.

use std::fmt::Write;

use bip39::{Language, Mnemonic};
use msgr_guard::{Secret, Vault};
use msgr_net::crypto::{Digest, IDPK, Key, Signer, expand, fill_random, h384, h512};
use zeroize::Zeroizing;

use crate::db::{Db, DbError};
use crate::model as m;
use crate::{Error, Result};

pub type Fingerprint = Digest;

pub struct Seed(Vault);

impl Secret for Seed {
    fn with<T>(&self, f: impl FnOnce(&[u8; 32]) -> T) -> T {
        self.0.with(f)
    }
}

impl Seed {
    pub fn generate() -> Result<Self> {
        Vault::new(|out| fill_random(out)).map(Self)
    }

    /// The one this database belongs to.
    pub(crate) fn stored(db: &Db) -> std::result::Result<Self, DbError> {
        let seed: Key = db.get(m::SEED)?.ok_or(DbError::Damaged)?;
        Ok(Self::from_bytes(&seed))
    }

    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        Self(Vault::of(bytes))
    }

    pub fn words(&self) -> Result<Zeroizing<String>> {
        let m = self.with(|seed| Mnemonic::from_entropy_in(Language::English, seed));
        let m = m.map_err(|_| Error::Format)?;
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
        Ok(Self::from_bytes(bytes))
    }
}

/// The secret half is made from the seed for every signature anew: there are few of them, and a ready key would lie in
/// ordinary memory all the time.
pub struct Identity {
    seed: Vault,
    public: Box<[u8; IDPK]>,
    fp: Fingerprint,
}

/// All of it inside `with`: what signing leaves on the stack is wiped there.
fn signing<T>(seed: &Vault, f: impl FnOnce(&Signer) -> Result<T>) -> Result<T> {
    seed.with(|seed| f(&Signer::derive(seed, "msgr/v1/id")?))
}

impl Identity {
    pub fn from_seed(seed: &Seed) -> Result<Self> {
        let seed = seed.with(Vault::of);
        let public = signing(&seed, |signer| Ok(Box::new(*signer.public())))?;
        let fp = fingerprint(&public);
        Ok(Self { seed, public, fp })
    }

    pub fn fingerprint(&self) -> Fingerprint {
        self.fp
    }

    pub fn public(&self) -> &[u8; IDPK] {
        &self.public
    }

    /// The seed itself. Whatever can be made from it goes through `derive`.
    pub(crate) fn root<T>(&self, f: impl FnOnce(&[u8; 32]) -> T) -> T {
        self.seed.with(f)
    }

    pub(crate) fn derive<const N: usize>(&self, label: &[&[u8]]) -> Result<Zeroizing<[u8; N]>> {
        self.seed.with(|seed| expand(seed, label))
    }

    pub(crate) fn sign(&self, ctx: &str, msg: &[u8]) -> Result<Vec<u8>> {
        signing(&self.seed, |signer| signer.sign(ctx, msg))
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
        assert_eq!(Seed::from_words(&messy).unwrap().with(|s| *s), seed.with(|s| *s));
    }

    /// The official BIP-39 vector (trezor/python-mnemonic, vectors.json).
    #[test]
    fn bip39_vector() {
        let words = "hamster diagram private dutch cause delay private meat slide toddler razor book \
                     happy fancy gospel tennis maple dilemma loan word shrug inflict delay length";
        let hex = "68a79eaca2324873eacc50cb9c6eca8cc68ea5d936f98787c60c7ebc74e6ce7c";
        let seed = Seed::from_words(words).unwrap();
        let got: String = seed.with(|s| s.iter().map(|b| format!("{b:02x}")).collect());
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
        let id = |b| Identity::from_seed(&Seed::from_bytes(&[b; 32])).unwrap().fingerprint();
        assert_eq!(id(1), id(1));
        assert_ne!(id(1), id(2));
        let code = safety_code(&id(1), &id(2));
        assert_eq!(code, safety_code(&id(2), &id(1)));
        assert_ne!(code, safety_code(&id(1), &id(3)));
        assert_eq!(code.len(), 12 * 5 + 11);
    }
}
