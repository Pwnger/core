//! A thin wrapper over aws-lc-rs: only the operations the protocol needs. The set is CNSA 2.0
//! (ML-KEM-1024, ML-DSA-87, AES-256, SHA-384/512) together with P-384 from CNSA 1.0.

use aws_lc_rs::encoding::{AsBigEndian, EcPrivateKeyBin};
use aws_lc_rs::{aead, agreement, digest, hkdf as lc_hkdf, hmac, kem, rand, signature};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{Error, Result};

pub const TAG: usize = 16;
pub const HASH: usize = 48;
/// The ML-KEM-1024 key and ciphertext have the same length.
pub const EK: usize = 1568;
pub const CT: usize = 1568;
/// A P-384 point without compression.
pub const POINT: usize = 97;
const EC_SIG: usize = 96;
pub const IDPK: usize = POINT + 2592;
pub const SIG: usize = EC_SIG + 4627;

pub type Key = Zeroizing<[u8; 32]>;

/// An array of any length: serde alone only handles up to 32 bytes.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct Bytes<const N: usize>(pub [u8; N]);

pub type Digest = Bytes<HASH>;
pub type Point = Bytes<POINT>;

impl<const N: usize> std::ops::Deref for Bytes<N> {
    type Target = [u8; N];

    fn deref(&self) -> &[u8; N] {
        &self.0
    }
}

impl<const N: usize> serde::Serialize for Bytes<N> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        self.0[..].serialize(s)
    }
}

impl<'de, const N: usize> serde::Deserialize<'de> for Bytes<N> {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        let raw = Zeroizing::new(Vec::<u8>::deserialize(d)?);
        raw[..].try_into().map(Self).map_err(|_| serde::de::Error::custom("length"))
    }
}

pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0; N];
    fill_random(&mut out)?;
    Ok(out)
}

pub fn fill_random(out: &mut [u8]) -> Result<()> {
    rand::fill(out).map_err(|_| Error::Crypto)
}

fn hash<const N: usize>(alg: &'static digest::Algorithm, parts: &[&[u8]]) -> [u8; N] {
    let mut ctx = digest::Context::new(alg);
    for p in parts {
        ctx.update(p);
    }
    let mut out = [0; N];
    for (o, b) in out.iter_mut().zip(ctx.finish().as_ref()) {
        *o = *b;
    }
    out
}

/// SHA-384 of something too long to hold in memory.
pub struct Hasher(digest::Context);

impl Default for Hasher {
    fn default() -> Self {
        Self(digest::Context::new(&digest::SHA384))
    }
}

impl Hasher {
    pub fn update(&mut self, part: &[u8]) {
        self.0.update(part);
    }

    pub fn finish(self) -> Digest {
        let mut out = Bytes([0; HASH]);
        out.0.copy_from_slice(self.0.finish().as_ref());
        out
    }
}

/// SHA-256, only for comparing what others have published with such a sum.
pub struct Sha256(digest::Context);

impl Default for Sha256 {
    fn default() -> Self {
        Self(digest::Context::new(&digest::SHA256))
    }
}

impl Sha256 {
    pub fn update(&mut self, part: &[u8]) {
        self.0.update(part);
    }

    pub fn finish(self) -> [u8; 32] {
        self.0.finish().as_ref().try_into().unwrap_or_default()
    }
}

pub fn h384(parts: &[&[u8]]) -> Digest {
    Bytes(hash(&digest::SHA384, parts))
}

/// The start of SHA-384 for short labels that vouch for nothing.
pub fn short_hash<const N: usize>(parts: &[&[u8]]) -> [u8; N] {
    const { assert!(N <= HASH) };
    hash(&digest::SHA384, parts)
}

pub fn h512(parts: &[&[u8]]) -> [u8; 64] {
    hash(&digest::SHA512, parts)
}

pub(crate) fn sha3_256(parts: &[&[u8]]) -> [u8; 32] {
    hash(&digest::SHA3_256, parts)
}

struct Len(usize);

impl lc_hkdf::KeyType for Len {
    fn len(&self) -> usize {
        self.0
    }
}

/// HKDF-SHA-512 (RFC 5869). `info` is joined from parts.
pub fn hkdf<const N: usize>(salt: &[u8], ikm: &[u8], info: &[&[u8]]) -> Result<Zeroizing<[u8; N]>> {
    let prk = lc_hkdf::Salt::new(lc_hkdf::HKDF_SHA512, salt).extract(ikm);
    let mut out = Zeroizing::new([0; N]);
    prk.expand(info, Len(N))
        .and_then(|okm| okm.fill(out.as_mut_slice()))
        .map_err(|_| Error::Crypto)?;
    Ok(out)
}

/// HKDF with an empty salt: derives a subkey from a key that is already random.
pub fn expand<const N: usize>(key: &[u8], info: &[&[u8]]) -> Result<Zeroizing<[u8; N]>> {
    hkdf(&[], key, info)
}

pub fn hmac384(key: &[u8], data: &[u8]) -> Zeroizing<[u8; HASH]> {
    let tag = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA384, key), data);
    let mut out = Zeroizing::new([0; HASH]);
    for (o, b) in out.iter_mut().zip(tag.as_ref()) {
        *o = *b;
    }
    out
}

pub const ZERO_NONCE: [u8; 12] = [0; 12];

fn aead_key(key: &[u8; 32]) -> Result<aead::LessSafeKey> {
    aead::UnboundKey::new(&aead::AES_256_GCM, key)
        .map(aead::LessSafeKey::new)
        .map_err(|_| Error::Crypto)
}

/// AES-256-GCM. A zero nonce is allowed only when the key is used once; with a random
/// nonce no more than 232 messages may be encrypted with one key (NIST SP 800-38D).
pub fn seal(key: &[u8; 32], nonce: [u8; 12], aad: &[u8], msg: Vec<u8>) -> Result<Vec<u8>> {
    // With room for the tag, or the buffer would move and leave the open text behind.
    let open = Zeroizing::new(msg);
    let mut msg = Vec::with_capacity(open.len() + TAG);
    msg.extend_from_slice(&open);
    aead_key(key)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(aad),
            &mut msg,
        )
        .map_err(|_| Error::Crypto)?;
    Ok(msg)
}

pub fn open(key: &[u8; 32], nonce: [u8; 12], aad: &[u8], ct: &[u8]) -> Result<Vec<u8>> {
    let mut buf = ct.to_vec();
    let len = aead_key(key)?
        .open_in_place(aead::Nonce::assume_unique_for_key(nonce), aead::Aad::from(aad), &mut buf)
        .map_err(|_| Error::Crypto)?
        .len();
    buf.truncate(len);
    Ok(buf)
}

/// The x coordinate of the shared P-384 point.
pub type Shared = Zeroizing<[u8; 48]>;

/// A private key for ECDH on P-384.
#[derive(Clone)]
pub struct EcSecret(Zeroizing<Vec<u8>>);

impl EcSecret {
    pub fn generate() -> Result<Self> {
        let key = agreement::PrivateKey::generate(&agreement::ECDH_P384);
        let raw: EcPrivateKeyBin<'_> =
            key.and_then(|k| k.as_be_bytes()).map_err(|_| Error::Crypto)?;
        Ok(Self(Zeroizing::new(raw.as_ref().to_vec())))
    }

    /// The library rejects zero and numbers not less than the group order.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let secret = Self(Zeroizing::new(bytes.to_vec()));
        secret.key()?;
        Ok(secret)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    fn key(&self) -> Result<agreement::PrivateKey> {
        agreement::PrivateKey::from_private_key(&agreement::ECDH_P384, &self.0)
            .map_err(|_| Error::Crypto)
    }

    pub fn public(&self) -> Result<Point> {
        let public = self.key()?.compute_public_key().map_err(|_| Error::Crypto)?;
        public.as_ref().try_into().map(Bytes).map_err(|_| Error::Crypto)
    }

    /// The library turns a point off the curve into an error.
    pub fn agree(&self, peer: &Point) -> Result<Shared> {
        // Other encodings of the same point are not accepted: a key must have one form.
        if peer.first() != Some(&4) {
            return Err(Error::Format);
        }
        let peer = agreement::UnparsedPublicKey::new(&agreement::ECDH_P384, &peer[..]);
        agreement::agree(&self.key()?, peer, Error::Crypto, |s| {
            let s: &[u8; 48] = s.try_into().map_err(|_| Error::Crypto)?;
            Ok(Zeroizing::new(*s))
        })
    }
}

/// The expanded ML-KEM-1024 private key and its public key: the library does not keep the seed.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct KemSecret {
    dk: Vec<u8>,
    #[zeroize(skip)]
    ek: Vec<u8>,
}

impl KemSecret {
    pub fn generate() -> Result<Self> {
        let key = kem::DecapsulationKey::generate(&kem::ML_KEM_1024).map_err(|_| Error::Crypto)?;
        let dk = key.key_bytes().map_err(|_| Error::Crypto)?.as_ref().to_vec();
        let ek = key
            .encapsulation_key()
            .and_then(|k| k.key_bytes().map(|b| b.as_ref().to_vec()))
            .map_err(|_| Error::Crypto)?;
        Ok(Self { dk, ek })
    }

    pub fn from_parts(dk: Vec<u8>, ek: Vec<u8>) -> Self {
        Self { dk, ek }
    }

    pub fn secret_bytes(&self) -> &[u8] {
        &self.dk
    }

    pub fn public(&self) -> &[u8] {
        &self.ek
    }

    pub fn decapsulate(&self, ct: &[u8]) -> Result<Key> {
        let key =
            kem::DecapsulationKey::new(&kem::ML_KEM_1024, &self.dk).map_err(|_| Error::Crypto)?;
        let ss = key.decapsulate(ct.into()).map_err(|_| Error::Crypto)?;
        let ss: &[u8; 32] = ss.as_ref().try_into().map_err(|_| Error::Crypto)?;
        Ok(Zeroizing::new(*ss))
    }
}

pub fn encapsulate(ek: &[u8]) -> Result<(Vec<u8>, Key)> {
    let key = kem::EncapsulationKey::new(&kem::ML_KEM_1024, ek).map_err(|_| Error::Crypto)?;
    let (ct, ss) = key.encapsulate().map_err(|_| Error::Crypto)?;
    let ss: &[u8; 32] = ss.as_ref().try_into().map_err(|_| Error::Crypto)?;
    Ok((ct.as_ref().to_vec(), Zeroizing::new(*ss)))
}

/// A hybrid signature: ECDSA P-384 with SHA-384 and ML-DSA-87. Both must be valid.
pub struct Signer {
    ec: signature::EcdsaKeyPair,
    dsa: signature::PqdsaKeyPair,
    public: Box<[u8; IDPK]>,
}

impl Signer {
    pub fn new(ec: &EcSecret, dsa_seed: &[u8; 32]) -> Result<Self> {
        use signature::KeyPair;
        let point = ec.public()?;
        let ec = signature::EcdsaKeyPair::from_private_key_and_public_key(
            &signature::ECDSA_P384_SHA384_FIXED_SIGNING,
            ec.as_bytes(),
            &point[..],
        )
        .map_err(|_| Error::Crypto)?;
        let dsa = signature::PqdsaKeyPair::from_seed(&signature::ML_DSA_87_SIGNING, dsa_seed)
            .map_err(|_| Error::Crypto)?;
        let public = [&point[..], dsa.public_key().as_ref()].concat();
        let public = public.into_boxed_slice().try_into().map_err(|_| Error::Crypto)?;
        Ok(Self { ec, dsa, public })
    }

    /// Both halves from one seed. The P-384 scalar is found by trying candidates (FIPS 186-5, A.2.2):
    /// one in 2190 falls outside the range.
    pub fn derive(seed: &[u8; 32], label: &str) -> Result<Self> {
        let part = |name: &[u8], n: u8| -> Result<Zeroizing<[u8; 48]>> {
            hkdf(b"msgr/v1/seed", seed, &[label.as_bytes(), name, &[n]])
        };
        let ec =
            (0..=u8::MAX).find_map(|n| EcSecret::from_bytes(&part(b"/p384", n).ok()?[..]).ok());
        let dsa = part(b"/ml-dsa-87", 0)?;
        Self::new(&ec.ok_or(Error::Crypto)?, dsa.first_chunk().ok_or(Error::Crypto)?)
    }

    pub fn public(&self) -> &[u8; IDPK] {
        &self.public
    }

    pub fn sign(&self, ctx: &str, msg: &[u8]) -> Result<Vec<u8>> {
        let msg = signed_message(ctx, msg);
        let ec = self.ec.sign(&rand::SystemRandom::new(), &msg).map_err(|_| Error::Crypto)?;
        let mut out = ec.as_ref().to_vec();
        out.resize(SIG, 0);
        let dsa = out.get_mut(EC_SIG..).ok_or(Error::Crypto)?;
        self.dsa.sign(&msg, dsa).map_err(|_| Error::Crypto)?;
        Ok(out)
    }
}

fn signed_message(ctx: &str, msg: &[u8]) -> Vec<u8> {
    [b"msgr/v1/sig/", ctx.as_bytes(), &[0], msg].concat()
}

pub fn verify(public: &[u8; IDPK], ctx: &str, msg: &[u8], sig: &[u8]) -> Result<()> {
    let msg = signed_message(ctx, msg);
    let (ec_pk, dsa_pk) = public.split_at_checked(POINT).ok_or(Error::Format)?;
    let (ec_sig, dsa_sig) = sig.split_at_checked(EC_SIG).ok_or(Error::Format)?;
    // The other ways to write the same point would give one key a second fingerprint.
    if ec_pk.first() != Some(&4) {
        return Err(Error::Format);
    }
    signature::UnparsedPublicKey::new(&signature::ECDSA_P384_SHA384_FIXED, ec_pk)
        .verify(&msg, ec_sig)
        .map_err(|_| Error::Crypto)?;
    signature::UnparsedPublicKey::new(&signature::ML_DSA_87, dsa_pk)
        .verify(&msg, dsa_sig)
        .map_err(|_| Error::Crypto)
}

pub fn same(a: &[u8], b: &[u8]) -> bool {
    aws_lc_rs::constant_time::verify_slices_are_equal(a, b).is_ok()
}
