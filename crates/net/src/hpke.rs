//! HPKE (RFC 9180), base mode, one suite: MLKEM1024-P384 0x0051, HKDF-SHA384, AES-256-GCM.
//! Built from aws-lc-rs primitives, because there is no ready HPKE there. Checked by the vector
//! of draft-ietf-hpke-pq-05, A.6.

use zeroize::Zeroizing;

use crate::crypto::{
    self, Bytes, CT, EK, EcSecret, HASH, KemSecret, Key, POINT, Point, Shared, hmac384, sha3_256,
};
use crate::{Error, Result};

pub const PK: usize = EK + POINT;
pub const ENC: usize = CT + POINT;

const LABEL: &[u8] = b"MLKEM1024-P384";
const SUITE: [u8; 10] = [b'H', b'P', b'K', b'E', 0, 0x51, 0, 2, 0, 2];

type Prk = Zeroizing<[u8; HASH]>;

#[derive(Clone)]
pub struct Secret {
    kem: KemSecret,
    ec: EcSecret,
    point: Point,
}

impl Secret {
    pub fn generate() -> Result<Self> {
        Self::from_parts(KemSecret::generate()?, EcSecret::generate()?)
    }

    pub fn from_parts(kem: KemSecret, ec: EcSecret) -> Result<Self> {
        let point = ec.public()?;
        Ok(Self { kem, ec, point })
    }

    pub fn kem(&self) -> &KemSecret {
        &self.kem
    }

    pub fn ec(&self) -> &EcSecret {
        &self.ec
    }

    pub fn public(&self) -> Vec<u8> {
        [self.kem.public(), &self.point[..]].concat()
    }

    fn decapsulate(&self, enc: &[u8; ENC]) -> Result<Key> {
        let (ct_m, ct_e) = enc.split_last_chunk().ok_or(Error::Format)?;
        let ct_e = Bytes(*ct_e);
        let ss_m = self.kem.decapsulate(ct_m)?;
        let ss_e = self.ec.agree(&ct_e)?;
        Ok(combine(&ss_m, &ss_e, &ct_e, &self.point))
    }
}

/// How the secrets are combined is set by the KEM itself (draft-irtf-cfrg-concrete-hybrid-kems-04, §4.3).
fn combine(ss_m: &Key, ss_e: &Shared, ct_e: &Point, pk_e: &Point) -> Key {
    Zeroizing::new(sha3_256(&[&ss_m[..], &ss_e[..], &ct_e[..], &pk_e[..], LABEL]))
}

fn encapsulate(pk: &[u8]) -> Result<([u8; ENC], Key)> {
    let (pk_m, pk_e) = pk.split_last_chunk().ok_or(Error::Format)?;
    let pk_e = Bytes(*pk_e);
    let (ct_m, ss_m) = crypto::encapsulate(pk_m)?;
    let eph = EcSecret::generate()?;
    let ct_e = eph.public()?;
    let ss_e = eph.agree(&pk_e)?;
    let enc = [&ct_m[..], &ct_e[..]].concat().try_into().map_err(|_| Error::Crypto)?;
    Ok((enc, combine(&ss_m, &ss_e, &ct_e, &pk_e)))
}

fn labeled_extract(salt: &[u8], label: &[u8], ikm: &[u8]) -> Prk {
    let data = Zeroizing::new([b"HPKE-v1", &SUITE[..], label, ikm].concat());
    hmac384(salt, &data)
}

/// All the lengths needed are at most 48, so HKDF-Expand is exactly one HMAC block.
fn labeled_expand<const N: usize>(
    prk: &Prk,
    label: &[u8],
    info: &[u8],
) -> Result<Zeroizing<[u8; N]>> {
    let len = u16::try_from(N).map_err(|_| Error::Limit)?.to_be_bytes();
    let block = hmac384(&prk[..], &[&len[..], b"HPKE-v1", &SUITE[..], label, info, &[1]].concat());
    let out = block.first_chunk::<N>().ok_or(Error::Limit)?;
    Ok(Zeroizing::new(*out))
}

/// The keys of one sending. This context must not encrypt a second time: there is no counter on purpose.
struct Context {
    key: Key,
    nonce: [u8; 12],
    exporter: Prk,
}

fn schedule(shared: &Key, info: &[u8]) -> Result<Context> {
    let psk_hash = labeled_extract(&[], b"psk_id_hash", &[]);
    let info_hash = labeled_extract(&[], b"info_hash", info);
    let ctx = [&[0][..], &psk_hash[..], &info_hash[..]].concat();
    let secret = labeled_extract(&shared[..], b"secret", &[]);
    Ok(Context {
        key: labeled_expand(&secret, b"key", &ctx)?,
        nonce: *labeled_expand::<12>(&secret, b"base_nonce", &ctx)?,
        exporter: labeled_expand(&secret, b"exp", &ctx)?,
    })
}

pub struct Exporter(Prk);

impl Exporter {
    pub fn export(&self, context: &[u8]) -> Result<Key> {
        labeled_expand(&self.0, b"sec", context)
    }
}

/// Returns `enc | ciphertext` and the exporter for the reply key.
pub fn seal(pk: &[u8], info: &[u8], aad: &[u8], msg: Vec<u8>) -> Result<(Vec<u8>, Exporter)> {
    let (enc, shared) = encapsulate(pk)?;
    let ctx = schedule(&shared, info)?;
    let ct = crypto::seal(&ctx.key, ctx.nonce, aad, msg)?;
    Ok(([&enc[..], &ct].concat(), Exporter(ctx.exporter)))
}

pub fn open(sk: &Secret, info: &[u8], aad: &[u8], sealed: &[u8]) -> Result<(Vec<u8>, Exporter)> {
    let (enc, ct) = sealed.split_first_chunk::<ENC>().ok_or(Error::Format)?;
    let ctx = schedule(&sk.decapsulate(enc)?, info)?;
    let msg = crypto::open(&ctx.key, ctx.nonce, aad, ct)?;
    Ok((msg, Exporter(ctx.exporter)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[allow(deprecated)] // the expanded key is needed exactly for aws-lc-rs
    use ml_kem::{ExpandedKeyEncoding, KeyExport, MlKem1024, Seed, kem::KeyInit};
    use shake::digest::{ExtendableOutput, Update, XofReader};

    fn vectors() -> std::collections::HashMap<String, Vec<u8>> {
        // The first occurrence of a key is taken: for sequences that is sequence=0.
        let mut map = std::collections::HashMap::new();
        for line in include_str!("../tests/vectors/hpke_mlkem1024_p384.txt").lines() {
            if let Some((k, v)) = line.split_once('=')
                && let Ok(v) = hex::decode(v)
            {
                map.entry(k.to_owned()).or_insert(v);
            }
        }
        map
    }

    /// aws-lc-rs takes no ML-KEM seed, so in the test the ml-kem crate expands it.
    pub(crate) fn secret_from_seed(seed: &[u8]) -> Secret {
        let mut xof = shake::Shake256::default();
        xof.update(seed);
        let mut expanded = [0u8; 64 + 48];
        xof.finalize_xof().read(&mut expanded);
        let kem_seed = Seed::try_from(&expanded[..64]).unwrap();
        let dk = ml_kem::DecapsulationKey::<MlKem1024>::new(&kem_seed);
        let ek = dk.encapsulation_key().to_bytes().to_vec();
        #[allow(deprecated)]
        let dk = dk.to_expanded_bytes().to_vec();
        let ec = EcSecret::from_bytes(&expanded[64..]).unwrap();
        Secret::from_parts(KemSecret::from_parts(dk, ek), ec).unwrap()
    }

    #[test]
    fn official_vector() {
        let v = vectors();
        let sk = secret_from_seed(&v["skRm"]);
        assert_eq!(sk.public(), v["pkRm"]);
        let enc: [u8; ENC] = v["enc"].clone().try_into().unwrap();
        let shared = sk.decapsulate(&enc).unwrap();
        assert_eq!(&shared[..], v["shared_secret"]);
        let ctx = schedule(&shared, &v["info"]).unwrap();
        assert_eq!(&ctx.key[..], v["key"]);
        assert_eq!(&ctx.nonce[..], v["base_nonce"]);
        assert_eq!(&ctx.exporter[..], v["exporter_secret"]);

        let sealed = [&v["enc"][..], &v["ct"]].concat();
        let (pt, exporter) = open(&sk, &v["info"], &v["aad"], &sealed).unwrap();
        assert_eq!(pt, v["pt"]);

        let text = include_str!("../tests/vectors/hpke_mlkem1024_p384.txt");
        let field = |name: &str| -> Vec<Vec<u8>> {
            text.lines()
                .filter_map(|l| l.strip_prefix(name)?.strip_prefix('='))
                .map(|h| hex::decode(h).unwrap())
                .collect()
        };
        let (contexts, values) = (field("exporter_context"), field("exported_value"));
        assert_eq!((contexts.len(), values.len()), (5, 5));
        for (c, want) in contexts.iter().zip(values) {
            assert_eq!(&exporter.export(c).unwrap()[..], want);
        }
    }

    #[test]
    fn round_trip_and_tampering() {
        let sk = Secret::generate().unwrap();
        let (sealed, a) = seal(&sk.public(), b"info", b"aad", b"hi".to_vec()).unwrap();
        let (msg, b) = open(&sk, b"info", b"aad", &sealed).unwrap();
        assert_eq!(msg, b"hi");
        assert_eq!(a.export(b"x").unwrap(), b.export(b"x").unwrap());

        for i in [0, CT, CT + 1, ENC, sealed.len() - 1] {
            let mut bad = sealed.clone();
            bad[i] ^= 1;
            assert!(open(&sk, b"info", b"aad", &bad).is_err(), "byte {i}");
        }
        assert!(open(&sk, b"other", b"aad", &sealed).is_err());
        assert!(open(&sk, b"info", b"other", &sealed).is_err());
        assert!(open(&Secret::generate().unwrap(), b"info", b"aad", &sealed).is_err());
        assert!(open(&sk, b"info", b"aad", &sealed[..ENC]).is_err());
        assert!(open(&sk, b"info", b"aad", &sealed[..10]).is_err());
    }
}
