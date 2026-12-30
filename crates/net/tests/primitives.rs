//! Official vectors: NIST ACVP (ML-KEM, ML-DSA), RFC and Wycheproof for the rest.
//! What is checked is what the protocol calls, not the library in itself.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use aws_lc_rs::signature::{
    ECDSA_P384_SHA384_FIXED, ML_DSA_87, ParsedPublicKey, PqdsaVerifier, UnparsedPublicKey,
};
use msgr_net::crypto::*;

struct Case {
    kind: &'static str,
    result: &'static str,
    fields: Vec<Vec<u8>>,
}

fn hex(s: &str) -> Vec<u8> {
    let digits = if s == "-" { "" } else { s };
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).unwrap())
        .collect()
}

fn cases(kind: &str) -> Vec<Case> {
    let all = include_str!("vectors/primitives.txt").lines().map(|l| {
        let mut parts = l.split(' ');
        let (kind, result) = (parts.next().unwrap(), parts.next().unwrap());
        Case { kind, result, fields: parts.map(hex).collect() }
    });
    let found: Vec<_> = all.filter(|c| c.kind == kind).collect();
    assert!(!found.is_empty(), "no vectors {kind}");
    found
}

fn a<const N: usize>(v: &[u8]) -> [u8; N] {
    v.try_into().unwrap()
}

#[test]
fn hashes() {
    // FIPS 180-4, the NIST examples for "abc".
    let sha384 = "cb00753f45a35e8bb5a03d699ac65007272c32ab0eded1631a8b605a43ff5bed\
                  8086072ba1e7cc2358baeca134c825a7";
    let sha512 = "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
                  2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f";
    assert_eq!(h384(&[b"abc"]).to_vec(), hex(sha384));
    assert_eq!(h384(&[b"a", b"", b"bc"]).to_vec(), hex(sha384), "the parts join together");
    assert_eq!(short_hash::<8>(&[b"abc"]).to_vec(), hex(&sha384[..16]));
    assert_eq!(h512(&[b"abc"]).to_vec(), hex(sha512));
}

#[test]
fn ecdh_p384() {
    for c in cases("ecdh384") {
        let [sk, pk, shared] = &c.fields[..] else { panic!() };
        let got = EcSecret::from_bytes(sk).and_then(|k| k.agree(&Bytes(a(pk))));
        assert_eq!(got.ok().map(|k| k.to_vec()), (c.result == "valid").then(|| shared.clone()));
    }
}

/// A private key is a number from 1 to n - 1, a point is written only uncompressed.
#[test]
fn p384_edges() {
    let order = hex("ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf\
                     581a0db248b0a77aecec196accc52973");
    let mut last = order.clone();
    last[47] -= 1;
    assert!(EcSecret::from_bytes(&last).is_ok());
    assert!(EcSecret::from_bytes(&order).is_err());
    assert!(EcSecret::from_bytes(&[0; 48]).is_err());
    let key = EcSecret::generate().unwrap();
    let mut hybrid = key.public().unwrap();
    hybrid.0[0] = 6 + (hybrid.0[96] & 1);
    assert!(key.agree(&hybrid).is_err());

    // The point with x = 0 is real, and the same point with x = p is a second encoding of the same key.
    let point = |x: &str| {
        let y = "c306610fb0ae5a159cf45c06069f22a6c5eb3641c602d42dea2c4b4f75550793\
                 406d80d2b91ad54f9048bd487af1ade1";
        Bytes(a(&hex(&["04", x, y].concat())))
    };
    assert!(key.agree(&point(&"0".repeat(96))).is_ok());
    let p = "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffe\
             ffffffff0000000000000000ffffffff";
    assert!(key.agree(&point(p)).is_err());
}

#[test]
fn ecdsa_p384_verify() {
    for c in cases("ecdsa384") {
        let [pk, msg, sig] = &c.fields[..] else { panic!() };
        let ok = UnparsedPublicKey::new(&ECDSA_P384_SHA384_FIXED, pk).verify(msg, sig).is_ok();
        assert_eq!(ok, c.result == "valid");
    }
}

#[test]
fn signer_matches_nist() {
    // RFC 6979, A.2.6: the private and public P-384 key.
    let secret = hex("6b9d3dad2e1b8c1c05b19875b6659f4de23c3b667bf297ba9aa47740787137d8\
                      96d5724e4c70a825f872c9ea60d2edf5");
    let point = hex("04ec3a4e415b4e19a4568618029f427fa5da9a8bc4ae92e02e06aae5286b300c64\
                     def8f0ea9055866064a254515480bc13\
                     8015d9b72d7d57244ea8ef9ac0c621896708a59367f9dfb9f54ca84b3f1c9db1\
                     288b231c3ae0d4fe7344fd2533264720");
    let secret = EcSecret::from_bytes(&secret).unwrap();
    for c in cases("mldsa87-seed") {
        let signer = Signer::new(&secret, &a(&c.fields[0])).unwrap();
        assert_eq!(signer.public()[..POINT], point);
        assert_eq!(signer.public()[POINT..], c.fields[1]);
        let sig = signer.sign("тест", b"msg").unwrap();
        verify(signer.public(), "тест", b"msg", &sig).unwrap();
        let mut hybrid = *signer.public();
        hybrid[0] = 6 + (hybrid[96] & 1);
        assert_eq!(verify(&hybrid, "тест", b"msg", &sig).err(), Some(msgr_net::Error::Format));
        // Each half of the signature is required.
        for i in [0, 95, 96, SIG - 1] {
            let mut bad = sig.clone();
            bad[i] ^= 1;
            assert!(verify(signer.public(), "тест", b"msg", &bad).is_err());
        }
        assert!(verify(signer.public(), "другой", b"msg", &sig).is_err());
        assert!(verify(signer.public(), "тест", b"msg", &sig[..SIG - 1]).is_err());
    }
}

#[test]
fn mldsa87_verify() {
    for c in cases("mldsa87-verify") {
        let [pk, msg, ctx, sig] = &c.fields[..] else { panic!() };
        let key = ParsedPublicKey::new(&ML_DSA_87, pk).unwrap();
        let ok = PqdsaVerifier::new(&key).unwrap().verify_with_context(msg, ctx, sig).is_ok();
        assert_eq!(ok, c.result == "valid");
    }
}

#[test]
fn aes256_gcm() {
    for c in cases("aes256gcm") {
        let [key, iv, aad, msg, ct] = &c.fields[..] else { panic!() };
        let opened = open(&a(key), a(iv), aad, ct);
        if c.result == "valid" {
            assert_eq!(opened.unwrap(), *msg);
            assert_eq!(seal(&a(key), a(iv), aad, msg.clone()).unwrap(), *ct);
        } else {
            assert!(opened.is_err());
        }
    }
}

#[test]
fn hmac_and_hkdf() {
    for c in cases("hmac384") {
        let [key, msg, tag] = &c.fields[..] else { panic!() };
        assert_eq!(hmac384(key, msg)[..] == tag[..], c.result == "valid");
    }
    for c in cases("hkdf512") {
        let [ikm, salt, info, okm] = &c.fields[..] else { panic!() };
        match okm.len() {
            32 => assert_eq!(hkdf::<32>(salt, ikm, &[info]).unwrap().to_vec(), *okm),
            _ => assert_eq!(hkdf::<64>(salt, ikm, &[info]).unwrap().to_vec(), *okm),
        }
    }
}

/// The library does not expose encapsulate with given randomness, so it is checked only by decrypting
/// its output; decapsulate and the key checks are checked by the NIST vectors.
#[test]
fn mlkem() {
    for c in cases("mlkem1024-dec") {
        let [dk, ek, ct, k] = &c.fields[..] else { panic!() };
        let secret = KemSecret::from_parts(dk.clone(), ek.clone());
        assert_eq!(secret.decapsulate(ct).unwrap().to_vec(), *k);
        let (ct, k) = encapsulate(ek).unwrap();
        assert_eq!(secret.decapsulate(&ct).unwrap(), k);
        assert!(secret.decapsulate(&ct[1..]).is_err());
    }
    for c in cases("mlkem1024-ek") {
        assert_eq!(encapsulate(&c.fields[0]).is_ok(), c.result == "valid");
    }
}
