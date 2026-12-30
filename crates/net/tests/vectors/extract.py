"""Builds primitives.txt from the official sets. Run:
    python3 -I extract.py <ACVP folder> <Wycheproof folder> > primitives.txt
ACVP:       github.com/usnistgov/ACVP-Server, gen-val/json-files/<name>/internalProjection.json -> <name>.json
Wycheproof: github.com/C2SP/wycheproof, testvectors_v1/<name>.json
A line: kind, result (valid / invalid / acceptable), fields in hex; an empty field is "-"."""
import json
import sys

acvp, wyche = sys.argv[1:3]


def groups(folder, name):
    with open(f"{folder}/{name}.json") as f:
        return json.load(f)["testGroups"]


def line(kind, result, *fields):
    print(kind, result, *[f.lower() or "-" for f in fields])


for g in groups(wyche, "ecdh_secp384r1_ecpoint_test"):
    for t in g["tests"]:
        # The private key is written as a number: we pad it to 48 bytes. The format allows no other point lengths.
        if len(t["public"]) == 2 * 97:
            line("ecdh384", t["result"], t["private"][-96:].rjust(96, "0"), t["public"], t["shared"])
for g in groups(wyche, "ecdsa_secp384r1_sha384_p1363_test"):
    for t in g["tests"]:
        line("ecdsa384", t["result"], g["publicKey"]["uncompressed"], t["msg"], t["sig"])
for g in groups(wyche, "aes_gcm_test"):
    for t in g["tests"]:
        if (g["keySize"], g["ivSize"], g["tagSize"]) == (256, 96, 128):
            line("aes256gcm", t["result"], t["key"], t["iv"], t["aad"], t["msg"], t["ct"] + t["tag"])
for g in groups(wyche, "hmac_sha384_test"):
    for t in g["tests"]:
        if g["tagSize"] == 384:
            line("hmac384", t["result"], t["key"], t["msg"], t["tag"])
for g in groups(wyche, "hkdf_sha512_test"):
    for t in g["tests"]:
        if t["size"] in (32, 64):
            line("hkdf512", t["result"], t["ikm"], t["salt"], t["info"], t["okm"])
for g in groups(acvp, "ML-DSA-keyGen-FIPS204"):
    if g["parameterSet"] == "ML-DSA-87":
        for t in g["tests"]:
            line("mldsa87-seed", "valid", t["seed"], t["pk"])
for g in groups(acvp, "ML-DSA-sigVer-FIPS204"):
    if g["parameterSet"] == "ML-DSA-87" and g.get("preHash") == "pure":
        for t in g["tests"]:
            line("mldsa87-verify", "valid" if t["testPassed"] else "invalid", t["pk"], t["message"], t["context"], t["signature"])
for g in groups(acvp, "ML-KEM-encapDecap-FIPS203"):
    if g["parameterSet"] != "ML-KEM-1024":
        continue
    for t in g["tests"]:
        if g["function"] == "decapsulation":
            # A spoiled ciphertext gives a pseudo-random key, not an error: k is always right.
            line("mlkem1024-dec", "valid", t["dk"], t["ek"], t["c"], t["k"])
        elif g["function"] == "encapsulationKeyCheck":
            line("mlkem1024-ek", "valid" if t["testPassed"] else "invalid", t["ek"])
