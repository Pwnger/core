#!/usr/bin/env python3
# Independent check against docs/specification.md: python3 verify.py [protocol-v2.json]
# Python 3.13, cryptography 43. Exit code 1 means there is a mismatch.
# The ML-KEM and ML-DSA implementations are meant only for checking the vectors.
# They do not run in constant time.

import base64
import hashlib
import hmac
import json
import re
import struct
import sys
import unicodedata
from functools import lru_cache
from itertools import islice
from pathlib import Path

from cryptography.exceptions import InvalidSignature, InvalidTag
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, ed25519, utils
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF


PREFIX = b"msgr/v1/"
NETWORK = b"msgr/v2/"
ZERO_NONCE = bytes(12)
CURVE = ec.SECP384R1()
ORDER = int(
    "ffffffffffffffffffffffffffffffffffffffffffffffff"
    "c7634d81f4372ddf581a0db248b0a77aecec196accc52973",
    16,
)

failures = 0


# ----------------------------------------------------------------------
# Diagnostics, bytes and primitives
# ----------------------------------------------------------------------

class Mismatch(Exception):
    pass


def show(x):
    if isinstance(x, bytes):
        if len(x) <= 8:
            return x.hex()
        return f"{len(x)} bytes, SHA384={H(x).hex()}"
    if isinstance(x, tuple):
        return "(" + ", ".join(map(show, x)) + ")"
    if isinstance(x, dict):
        return "{" + ", ".join(f"{show(k)}: {show(v)}" for k, v in x.items()) + "}"
    return repr(x)


def equal(expected, actual, field="value"):
    if expected != actual:
        where = ""
        if isinstance(expected, bytes) and isinstance(actual, bytes):
            pos = next(
                (i for i, (a, b_) in enumerate(zip(expected, actual))
                 if a != b_),
                min(len(expected), len(actual)),
            )
            where = f", first difference at offset {pos}"
        raise Mismatch(
            f"{field}: expected {show(expected)}, "
            f"got {show(actual)}{where}"
        )
    return actual


def require(condition, expected, actual):
    if not condition:
        raise Mismatch(
            f"expected {expected}, got {show(actual)}"
        )


def fields(obj, names):
    require(isinstance(obj, dict), "a JSON object", type(obj).__name__)
    equal(sorted(names.split() if isinstance(names, str) else names),
          sorted(obj), "set of fields")


def check(name, fn, *args, group=False):
    global failures
    try:
        result = fn(*args)
    except Exception as exc:
        failures += 1
        if isinstance(exc, Mismatch):
            reason = str(exc)
        elif isinstance(exc, InvalidTag):
            reason = "expected a valid AES-GCM tag, got an invalid one"
        elif isinstance(exc, InvalidSignature):
            reason = "expected a valid ECDSA signature, got an invalid one"
        elif isinstance(exc, KeyError):
            reason = f"expected field {exc}, got no such field"
        else:
            reason = (
                "expected success, got "
                f"{type(exc).__name__}: {exc}"
            )
        print(f"FAIL {name}: {reason}")
        return None
    if not group:
        print(f"OK {name}")
    return result


def B(value):
    if isinstance(value, bytes):
        return value
    require(isinstance(value, str), "a hex string", type(value).__name__)
    value = value.removeprefix("hex:")
    # Support for the short notation of bytes from the description of the JSON structure.
    match = re.fullmatch(r"([0-9a-fA-F]{2})\s*×\s*(\d+)", value)
    if match:
        count = int(match[2])
        require(count <= 8 * 1024 * 1024, "at most 8 MiB", count)
        return bytes.fromhex(match[1]) * count
    return bytes.fromhex(value)


def size(data, n):
    equal(n, len(data), "length in bytes")
    return data


def fixed(value, n):
    return size(B(value), n)


def U(x, n=1):
    require(type(x) is int and 0 <= x < (1 << (8 * n)),
            f"u{8*n}", x)
    return x.to_bytes(n, "big")


def I(data):
    return int.from_bytes(data, "big")


def pad(data, n):
    require(len(data) <= n, f"at most {n} bytes", len(data))
    return data.ljust(n, b"\x00")


class Reader:
    def __init__(self, data):
        self.data = data
        self.pos = 0

    def left(self):
        return len(self.data) - self.pos

    def take(self, n):
        require(0 <= n <= self.left(),
                f"{n} bytes at offset {self.pos}", self.left())
        self.pos += n
        return self.data[self.pos - n:self.pos]

    def uint(self, n=1):
        return I(self.take(n))

    def var(self, n=1):
        return self.take(self.uint(n))

    def end(self):
        equal(0, self.left(), "unread remainder")


def H(data):
    return hashlib.sha384(data).digest()


def H512(data):
    return hashlib.sha512(data).digest()


def shake(data, n):
    return hashlib.shake_256(data).digest(n)


def kdf(salt, ikm, info, n):
    return HKDF(
        algorithm=hashes.SHA512(),
        length=n,
        salt=salt,
        info=info,
    ).derive(ikm)


def exp(key, info, n):
    return kdf(b"", key, info, n)


def seal(key, plain, aad=b"", nonce=ZERO_NONCE):
    return AESGCM(size(key, 32)).encrypt(size(nonce, 12), plain, aad)


def open_aead(key, ciphertext, aad=b"", nonce=ZERO_NONCE):
    return AESGCM(size(key, 32)).decrypt(
        size(nonce, 12), ciphertext, aad
    )


def private_key(raw):
    d = I(size(raw, 48))
    require(0 < d < ORDER, "a P-384 scalar in range",
            "scalar out of range")
    return ec.derive_private_key(d, CURVE)


def public_key(raw):
    size(raw, 97)
    equal(4, raw[0], "P-384 point format")
    try:
        return ec.EllipticCurvePublicKey.from_encoded_point(CURVE, raw)
    except ValueError as exc:
        # Every version of the library words it in its own way.
        raise ValueError("not a point of the curve") from exc


def public_bytes(key):
    return key.public_key().public_bytes(
        serialization.Encoding.X962,
        serialization.PublicFormat.UncompressedPoint,
    )


def ecdh(secret, peer):
    return size(
        private_key(secret).exchange(ec.ECDH(), public_key(peer)),
        48,
    )


# ----------------------------------------------------------------------
# BIP-39 English
# ----------------------------------------------------------------------

WORDS = """
abandon ability able about above absent absorb abstract absurd abuse access accident account accuse achieve acid
acoustic acquire across act action actor actress actual adapt add addict address adjust admit adult advance
advice aerobic affair afford afraid again age agent agree ahead aim air airport aisle alarm album
alcohol alert alien all alley allow almost alone alpha already also alter always amateur amazing among
amount amused analyst anchor ancient anger angle angry animal ankle announce annual another answer antenna antique
anxiety any apart apology appear apple approve april arch arctic area arena argue arm armed armor
army around arrange arrest arrive arrow art artefact artist artwork ask aspect assault asset assist assume
asthma athlete atom attack attend attitude attract auction audit august aunt author auto autumn average avocado
avoid awake aware away awesome awful awkward axis baby bachelor bacon badge bag balance balcony ball
bamboo banana banner bar barely bargain barrel base basic basket battle beach bean beauty because become
beef before begin behave behind believe below belt bench benefit best betray better between beyond bicycle
bid bike bind biology bird birth bitter black blade blame blanket blast bleak bless blind blood
blossom blouse blue blur blush board boat body boil bomb bone bonus book boost border boring
borrow boss bottom bounce box boy bracket brain brand brass brave bread breeze brick bridge brief
bright bring brisk broccoli broken bronze broom brother brown brush bubble buddy budget buffalo build bulb
bulk bullet bundle bunker burden burger burst bus business busy butter buyer buzz cabbage cabin cable
cactus cage cake call calm camera camp can canal cancel candy cannon canoe canvas canyon capable capital
captain car carbon card cargo carpet carry cart case cash casino castle casual cat catalog catch
category cattle caught cause caution cave ceiling celery cement census century cereal certain chair chalk champion
change chaos chapter charge chase chat cheap check cheese chef cherry chest chicken chief child chimney
choice choose chronic chuckle chunk churn cigar cinnamon circle citizen city civil claim clap clarify claw
clay clean clerk clever click client cliff climb clinic clip clock clog close cloth cloud clown
club clump cluster clutch coach coast coconut code coffee coil coin collect color column combine come
comfort comic common company concert conduct confirm congress connect consider control convince cook cool copper copy
coral core corn correct cost cotton couch country couple course cousin cover coyote crack cradle craft
cram crane crash crater crawl crazy cream credit creek crew cricket crime crisp critic crop cross
crouch crowd crucial cruel cruise crumble crunch crush cry crystal cube culture cup cupboard curious current
curtain curve cushion custom cute cycle dad damage damp dance danger daring dash daughter dawn day
deal debate debris decade december decide decline decorate decrease deer defense define defy degree delay deliver
demand demise denial dentist deny depart depend deposit depth deputy derive describe desert design desk despair
destroy detail detect develop device devote diagram dial diamond diary dice diesel diet differ digital dignity
dilemma dinner dinosaur direct dirt disagree discover disease dish dismiss disorder display distance divert divide divorce
dizzy doctor document dog doll dolphin domain donate donkey donor door dose double dove draft dragon
drama drastic draw dream dress drift drill drink drip drive drop drum dry duck dumb dune
during dust dutch duty dwarf dynamic eager eagle early earn earth easily east easy echo ecology
economy edge edit educate effort egg eight either elbow elder electric elegant element elephant elevator elite
else embark embody embrace emerge emotion employ empower empty enable enact end endless endorse enemy energy
enforce engage engine enhance enjoy enlist enough enrich enroll ensure enter entire entry envelope episode equal
equip era erase erode erosion error erupt escape essay essence estate eternal ethics evidence evil evoke
evolve exact example excess exchange excite exclude excuse execute exercise exhaust exhibit exile exist exit exotic
expand expect expire explain expose express extend extra eye eyebrow fabric face faculty fade faint faith
fall false fame family famous fan fancy fantasy farm fashion fat fatal father fatigue fault favorite
feature february federal fee feed feel female fence festival fetch fever few fiber fiction field figure
file film filter final find fine finger finish fire firm first fiscal fish fit fitness fix
flag flame flash flat flavor flee flight flip float flock floor flower fluid flush fly foam
focus fog foil fold follow food foot force forest forget fork fortune forum forward fossil foster
found fox fragile frame frequent fresh friend fringe frog front frost frown frozen fruit fuel fun
funny furnace fury future gadget gain galaxy gallery game gap garage garbage garden garlic garment gas
gasp gate gather gauge gaze general genius genre gentle genuine gesture ghost giant gift giggle ginger
giraffe girl give glad glance glare glass glide glimpse globe gloom glory glove glow glue goat
goddess gold good goose gorilla gospel gossip govern gown grab grace grain grant grape grass gravity
great green grid grief grit grocery group grow grunt guard guess guide guilt guitar gun gym
habit hair half hammer hamster hand happy harbor hard harsh harvest hat have hawk hazard head
health heart heavy hedgehog height hello helmet help hen hero hidden high hill hint hip hire
history hobby hockey hold hole holiday hollow home honey hood hope horn horror horse hospital host
hotel hour hover hub huge human humble humor hundred hungry hunt hurdle hurry hurt husband hybrid
ice icon idea identify idle ignore ill illegal illness image imitate immense immune impact impose improve
impulse inch include income increase index indicate indoor industry infant inflict inform inhale inherit initial inject
injury inmate inner innocent input inquiry insane insect inside inspire install intact interest into invest invite
involve iron island isolate issue item ivory jacket jaguar jar jazz jealous jeans jelly jewel job
join joke journey joy judge juice jump jungle junior junk just kangaroo keen keep ketchup key
kick kid kidney kind kingdom kiss kit kitchen kite kitten kiwi knee knife knock know lab
label labor ladder lady lake lamp language laptop large later latin laugh laundry lava law lawn
lawsuit layer lazy leader leaf learn leave lecture left leg legal legend leisure lemon lend length
lens leopard lesson letter level liar liberty library license life lift light like limb limit link
lion liquid list little live lizard load loan lobster local lock logic lonely long loop lottery
loud lounge love loyal lucky luggage lumber lunar lunch luxury lyrics machine mad magic magnet maid
mail main major make mammal man manage mandate mango mansion manual maple marble march margin marine
market marriage mask mass master match material math matrix matter maximum maze meadow mean measure meat
mechanic medal media melody melt member memory mention menu mercy merge merit merry mesh message metal
method middle midnight milk million mimic mind minimum minor minute miracle mirror misery miss mistake mix
mixed mixture mobile model modify mom moment monitor monkey monster month moon moral more morning mosquito
mother motion motor mountain mouse move movie much muffin mule multiply muscle museum mushroom music must
mutual myself mystery myth naive name napkin narrow nasty nation nature near neck need negative neglect
neither nephew nerve nest net network neutral never news next nice night noble noise nominee noodle
normal north nose notable note nothing notice novel now nuclear number nurse nut oak obey object
oblige obscure observe obtain obvious occur ocean october odor off offer office often oil okay old
olive olympic omit once one onion online only open opera opinion oppose option orange orbit orchard
order ordinary organ orient original orphan ostrich other outdoor outer output outside oval oven over own
owner oxygen oyster ozone pact paddle page pair palace palm panda panel panic panther paper parade
parent park parrot party pass patch path patient patrol pattern pause pave payment peace peanut pear
peasant pelican pen penalty pencil people pepper perfect permit person pet phone photo phrase physical piano
picnic picture piece pig pigeon pill pilot pink pioneer pipe pistol pitch pizza place planet plastic
plate play please pledge pluck plug plunge poem poet point polar pole police pond pony pool
popular portion position possible post potato pottery poverty powder power practice praise predict prefer prepare present
pretty prevent price pride primary print priority prison private prize problem process produce profit program project
promote proof property prosper protect proud provide public pudding pull pulp pulse pumpkin punch pupil puppy
purchase purity purpose purse push put puzzle pyramid quality quantum quarter question quick quit quiz quote
rabbit raccoon race rack radar radio rail rain raise rally ramp ranch random range rapid rare
rate rather raven raw razor ready real reason rebel rebuild recall receive recipe record recycle reduce
reflect reform refuse region regret regular reject relax release relief rely remain remember remind remove render
renew rent reopen repair repeat replace report require rescue resemble resist resource response result retire retreat
return reunion reveal review reward rhythm rib ribbon rice rich ride ridge rifle right rigid ring
riot ripple risk ritual rival river road roast robot robust rocket romance roof rookie room rose
rotate rough round route royal rubber rude rug rule run runway rural sad saddle sadness safe
sail salad salmon salon salt salute same sample sand satisfy satoshi sauce sausage save say scale
scan scare scatter scene scheme school science scissors scorpion scout scrap screen script scrub sea search
season seat second secret section security seed seek segment select sell seminar senior sense sentence series
service session settle setup seven shadow shaft shallow share shed shell sheriff shield shift shine ship
shiver shock shoe shoot shop short shoulder shove shrimp shrug shuffle shy sibling sick side siege
sight sign silent silk silly silver similar simple since sing siren sister situate six size skate
sketch ski skill skin skirt skull slab slam sleep slender slice slide slight slim slogan slot
slow slush small smart smile smoke smooth snack snake snap sniff snow soap soccer social sock
soda soft solar soldier solid solution solve someone song soon sorry sort soul sound soup source
south space spare spatial spawn speak special speed spell spend sphere spice spider spike spin spirit
split spoil sponsor spoon sport spot spray spread spring spy square squeeze squirrel stable stadium staff
stage stairs stamp stand start state stay steak steel stem step stereo stick still sting stock
stomach stone stool story stove strategy street strike strong struggle student stuff stumble style subject submit
subway success such sudden suffer sugar suggest suit summer sun sunny sunset super supply supreme sure
surface surge surprise surround survey suspect sustain swallow swamp swap swarm swear sweet swift swim swing
switch sword symbol symptom syrup system table tackle tag tail talent talk tank tape target task
taste tattoo taxi teach team tell ten tenant tennis tent term test text thank that theme
then theory there they thing this thought three thrive throw thumb thunder ticket tide tiger tilt
timber time tiny tip tired tissue title toast tobacco today toddler toe together toilet token tomato
tomorrow tone tongue tonight tool tooth top topic topple torch tornado tortoise toss total tourist toward
tower town toy track trade traffic tragic train transfer trap trash travel tray treat tree trend
trial tribe trick trigger trim trip trophy trouble truck true truly trumpet trust truth try tube
tuition tumble tuna tunnel turkey turn turtle twelve twenty twice twin twist two type typical ugly
umbrella unable unaware uncle uncover under undo unfair unfold unhappy uniform unique unit universe unknown unlock
until unusual unveil update upgrade uphold upon upper upset urban urge usage use used useful useless
usual utility vacant vacuum vague valid valley valve van vanish vapor various vast vault vehicle velvet
vendor venture venue verb verify version very vessel veteran viable vibrant vicious victory video view village
vintage violin virtual virus visa visit visual vital vivid vocal voice void volcano volume vote voyage
wage wagon wait walk wall walnut want warfare warm warrior wash wasp waste water wave way
wealth weapon wear weasel weather web wedding weekend weird welcome west wet whale what wheat wheel
when where whip whisper wide width wife wild will win window wine wing wink winner winter
wire wisdom wise wish witness wolf woman wonder wood wool word work world worry worth wrap
wreck wrestle wrist write wrong yard year yellow you young youth zebra zero zone zoo
""".split()


def mnemonic(seed):
    size(seed, 32)
    equal(2048, len(WORDS), "size of the BIP-39 list")
    equal(2048, len(set(WORDS)), "number of unique BIP-39 words")
    equal(True, WORDS == sorted(WORDS), "order of BIP-39 words")
    value = I(seed + hashlib.sha256(seed).digest()[:1])
    return " ".join(
        WORDS[(value >> (11 * i)) & 2047]
        for i in range(23, -1, -1)
    )


# ----------------------------------------------------------------------
# Common arithmetic of FIPS 203 and FIPS 204
#
# Polynomials are lists of 256 coefficients.
# The internal FIPS encodings use the low bits first.
# ----------------------------------------------------------------------

KQ = 3329
DQ = 8380417


def unpack_poly(data, bits):
    size(data, 32 * bits)
    value = int.from_bytes(data, "little")
    mask = (1 << bits) - 1
    return [(value >> (bits * i)) & mask for i in range(256)]


def pack_poly(poly, bits):
    equal(256, len(poly), "number of coefficients")
    limit = 1 << bits
    require(all(0 <= x < limit for x in poly),
            f"coefficients from 0 to {limit-1}",
            "coefficient out of range")
    value = sum(x << (bits * i) for i, x in enumerate(poly))
    return value.to_bytes(32 * bits, "little")


def unpack_vec(data, count, bits):
    width = 32 * bits
    size(data, count * width)
    return [
        unpack_poly(data[i:i + width], bits)
        for i in range(0, len(data), width)
    ]


def pack_vec(vec, bits):
    return b"".join(pack_poly(p, bits) for p in vec)


def xof_bytes(data, security):
    xof = (hashlib.shake_128 if security == 128
           else hashlib.shake_256)(data)
    length = 1024
    previous = 0
    while True:
        block = xof.digest(length)
        yield from block[previous:]
        previous = length
        length *= 2


def reverse_bits(x, n):
    result = 0
    for _ in range(n):
        result = (result << 1) | (x & 1)
        x >>= 1
    return result


@lru_cache(maxsize=None)
def roots(q, inverse):
    if q == KQ:
        zeta, levels = 17, 7
    elif q == DQ:
        zeta, levels = 1753, 8
    else:
        raise ValueError("unknown NTT modulus")
    if inverse:
        zeta = pow(zeta, -1, q)
    return tuple(
        pow(zeta, reverse_bits(i, levels), q)
        for i in range(1 << levels)
    )


def ntt(poly, q, inverse=False):
    equal(256, len(poly), "size of the NTT polynomial")
    zetas = roots(q, inverse)
    levels = 7 if q == KQ else 8
    stages = range(levels - 1, -1, -1) if inverse else range(levels)
    a = [x % q for x in poly]

    for stage in stages:
        groups = 1 << stage
        half = 128 // groups
        for group in range(groups):
            zeta = zetas[groups + group]
            start = 2 * group * half
            for j in range(start, start + half):
                x, y = a[j], a[j + half]
                if inverse:
                    a[j] = (x + y) % q
                    a[j + half] = ((x - y) * zeta) % q
                else:
                    t = zeta * y
                    a[j] = (x + t) % q
                    a[j + half] = (x - t) % q

    if inverse:
        scale = pow(1 << levels, -1, q)
        a = [(x * scale) % q for x in a]
    return a


def invntt(poly, q):
    return ntt(poly, q, True)


@lru_cache(maxsize=1)
def kem_gammas():
    return tuple(
        pow(17, 2 * reverse_bits(i, 7) + 1, KQ)
        for i in range(128)
    )


def kem_dot(a, b):
    equal(len(a), len(b), "dimension of the ML-KEM product")
    result = [0] * 256
    gammas = kem_gammas()

    for p, r in zip(a, b):
        for i, gamma in enumerate(gammas):
            j = 2 * i
            x, y = p[j], p[j + 1]
            u, v = r[j], r[j + 1]
            result[j] += x * u + gamma * y * v
            result[j + 1] += x * v + y * u

    return [x % KQ for x in result]


def dsa_dot(a, b):
    equal(len(a), len(b), "dimension of the ML-DSA product")
    result = [0] * 256
    for p, r in zip(a, b):
        for j in range(256):
            result[j] += p[j] * r[j]
    return [x % DQ for x in result]


def arithmetic_self_check():
    a = list(range(256))
    x = [0] * 256
    y = [0] * 256
    x[255] = 1
    y[1] = 1

    for q, dot in ((KQ, kem_dot), (DQ, dsa_dot)):
        equal(a, invntt(ntt(a, q), q), "NTT invertibility")
        product = invntt(dot([ntt(x, q)], [ntt(y, q)]), q)
        equal([q - 1] + [0] * 255, product, "X^256 = -1")

    for bits in (1, 3, 4, 5, 10, 11, 12, 13, 20):
        poly = [i % (1 << bits) for i in range(256)]
        equal(poly, unpack_poly(pack_poly(poly, bits), bits),
              f"polynomial encoding, {bits} bits")


# ----------------------------------------------------------------------
# ML-KEM-1024, FIPS 203
# k=4, eta1=eta2=2, du=11, dv=5
# ----------------------------------------------------------------------

def kem_sample_ntt(seed):
    stream = xof_bytes(seed, 128)
    result = []

    while len(result) < 256:
        a, b_, c = next(stream), next(stream), next(stream)
        d1 = a + 256 * (b_ & 15)
        d2 = (b_ >> 4) + 16 * c
        if d1 < KQ:
            result.append(d1)
        if len(result) < 256 and d2 < KQ:
            result.append(d2)

    return result


def kem_cbd(seed, counter):
    raw = shake(seed + U(counter), 128)
    result = []
    for byte in raw:
        for v in (byte & 15, byte >> 4):
            result.append(
                ((v & 3).bit_count() - (v >> 2).bit_count()) % KQ
            )
    return result


def kem_compress(poly, bits):
    scale = 1 << bits
    return [
        (((x % KQ) * scale + KQ // 2) // KQ) % scale
        for x in poly
    ]


def kem_decompress(poly, bits):
    return [
        (KQ * x + (1 << (bits - 1))) >> bits
        for x in poly
    ]


def kem_check_ek(ek):
    size(ek, 1568)
    t = unpack_vec(ek[:1536], 4, 12)
    require(all(x < KQ for p in t for x in p),
            "a canonical ML-KEM-1024 public key",
            "coefficient not below q")
    return t, ek[1536:]


def kem_check_dk(dk):
    size(dk, 3168)
    ek = dk[1536:3104]
    expected_hash = dk[3104:3136]
    actual_hash = hashlib.sha3_256(ek).digest()
    equal(expected_hash, actual_hash, "H(ek) inside dk")
    kem_check_ek(ek)
    s = unpack_vec(dk[:1536], 4, 12)
    require(all(x < KQ for p in s for x in p),
            "canonical coefficients of the ML-KEM secret key",
            "coefficient not below q")
    return ek


def kem_pke_encrypt(ek, message, coins):
    t, rho = kem_check_ek(ek)
    size(message, 32)
    size(coins, 32)

    y = [kem_cbd(coins, i) for i in range(4)]
    e1 = [kem_cbd(coins, i) for i in range(4, 8)]
    e2 = kem_cbd(coins, 8)
    yhat = [ntt(p, KQ) for p in y]

    u = []
    for i in range(4):
        # Row i of the matrix A^T.
        row = [
            kem_sample_ntt(rho + bytes((i, j)))
            for j in range(4)
        ]
        product = invntt(kem_dot(row, yhat), KQ)
        u.append([(a + b_) % KQ for a, b_ in zip(product, e1[i])])

    mu = kem_decompress(unpack_poly(message, 1), 1)
    product = invntt(kem_dot(t, yhat), KQ)
    v = [
        (a + b_ + c) % KQ
        for a, b_, c in zip(product, e2, mu)
    ]

    c1 = pack_vec([kem_compress(p, 11) for p in u], 11)
    c2 = pack_poly(kem_compress(v, 5), 5)
    return size(c1 + c2, 1568)


def kem_pke_decrypt(dk_pke, ciphertext):
    size(dk_pke, 1536)
    size(ciphertext, 1568)

    s = unpack_vec(dk_pke, 4, 12)
    u = [
        kem_decompress(p, 11)
        for p in unpack_vec(ciphertext[:1408], 4, 11)
    ]
    v = kem_decompress(unpack_poly(ciphertext[1408:], 5), 5)

    uhat = [ntt(p, KQ) for p in u]
    product = invntt(kem_dot(s, uhat), KQ)
    w = [(a - b_) % KQ for a, b_ in zip(v, product)]

    return pack_poly(kem_compress(w, 1), 1)


def kem_encaps_internal(ek, message):
    kem_check_ek(ek)
    size(message, 32)
    digest = hashlib.sha3_512(
        message + hashlib.sha3_256(ek).digest()
    ).digest()
    shared, coins = digest[:32], digest[32:]
    return kem_pke_encrypt(ek, message, coins), shared


def kem_decaps(dk, ciphertext):
    # FIPS 203, ML-KEM.Decaps and ML-KEM.Decaps_internal.
    ek = kem_check_dk(dk)
    size(ciphertext, 1568)

    message = kem_pke_decrypt(dk[:1536], ciphertext)
    digest = hashlib.sha3_512(message + dk[3104:3136]).digest()
    shared, coins = digest[:32], digest[32:]
    rejected = shake(dk[3136:3168] + ciphertext, 32)
    repeated = kem_pke_encrypt(ek, message, coins)

    if not hmac.compare_digest(ciphertext, repeated):
        return rejected
    return shared


def kem_reconstruct_encaps(ek, dk, ciphertext):
    # The vectors do not have the sender's random m.
    # We recover it with the recipient's K-PKE.Decrypt,
    # then repeat Encaps_internal independently.
    equal(ek, kem_check_dk(dk), "public key inside dk")
    message = kem_pke_decrypt(dk[:1536], ciphertext)
    repeated, shared = kem_encaps_internal(ek, message)
    equal(ciphertext, repeated, "ML-KEM re-encapsulation")
    return shared


# ----------------------------------------------------------------------
# ML-DSA-87, FIPS 204
# k=8, l=7, eta=2, tau=60, beta=120, omega=75
# ----------------------------------------------------------------------

D_K = 8
D_L = 7
D_ETA = 2
D_TAU = 60
D_BETA = 120
D_GAMMA1 = 1 << 19
D_GAMMA2 = (DQ - 1) // 32
D_OMEGA = 75
D_D = 13


def dsa_rej_ntt(seed):
    stream = xof_bytes(seed, 128)
    result = []
    while len(result) < 256:
        value = (
            next(stream)
            | (next(stream) << 8)
            | ((next(stream) & 127) << 16)
        )
        if value < DQ:
            result.append(value)
    return result


def dsa_rej_bounded(seed):
    stream = xof_bytes(seed, 256)
    result = []
    while len(result) < 256:
        byte = next(stream)
        for nibble in (byte & 15, byte >> 4):
            if nibble < 15:
                result.append(D_ETA - (nibble % 5))
                if len(result) == 256:
                    break
    return result


@lru_cache(maxsize=8)
def dsa_matrix(rho):
    size(rho, 32)
    return tuple(
        tuple(
            dsa_rej_ntt(rho + bytes((j, i)))
            for j in range(D_L)
        )
        for i in range(D_K)
    )


def power2round(x):
    x %= DQ
    high = (x + (1 << (D_D - 1)) - 1) >> D_D
    return high, x - (high << D_D)


def dsa_keygen(seed):
    # FIPS 204, ML-DSA.KeyGen_internal.
    size(seed, 32)
    expanded = shake(seed + bytes((D_K, D_L)), 128)
    rho = expanded[:32]
    rhoprime = expanded[32:96]
    key = expanded[96:]

    matrix = dsa_matrix(rho)
    secret = [
        dsa_rej_bounded(rhoprime + i.to_bytes(2, "little"))
        for i in range(D_L + D_K)
    ]
    s1, s2 = secret[:D_L], secret[D_L:]
    s1hat = [ntt(p, DQ) for p in s1]

    t1 = []
    t0 = []
    for row, error in zip(matrix, s2):
        product = invntt(dsa_dot(row, s1hat), DQ)
        rounded = [
            power2round(a + b_)
            for a, b_ in zip(product, error)
        ]
        t1.append([a for a, _ in rounded])
        t0.append([b_ for _, b_ in rounded])

    pk = rho + pack_vec(t1, 10)
    tr = shake(pk, 64)
    encoded_secret = pack_vec(
        [[D_ETA - x for x in p] for p in secret], 3
    )
    encoded_low = pack_vec(
        [[(1 << (D_D - 1)) - x for x in p] for p in t0], 13
    )
    sk = rho + key + tr + encoded_secret + encoded_low
    return size(pk, 2592), size(sk, 4896)


def dsa_sample_in_ball(seed):
    size(seed, 64)
    stream = xof_bytes(seed, 256)
    signs = int.from_bytes(bytes(islice(stream, 8)), "little")
    result = [0] * 256

    for i in range(256 - D_TAU, 256):
        j = next(stream)
        while j > i:
            j = next(stream)
        result[i] = result[j]
        result[j] = 1 - 2 * (signs & 1)
        signs >>= 1

    return result


def dsa_decode_signature(signature):
    size(signature, 4627)
    challenge = signature[:64]
    encoded_z = signature[64:4544]
    encoded_h = signature[4544:]

    z = [
        [D_GAMMA1 - x for x in p]
        for p in unpack_vec(encoded_z, D_L, 20)
    ]

    hints = []
    start = 0
    for i in range(D_K):
        end = encoded_h[D_OMEGA + i]
        require(start <= end <= D_OMEGA,
                "a canonical ML-DSA hint bound", end)
        positions = encoded_h[start:end]
        require(all(a < b_ for a, b_ in zip(positions, positions[1:])),
                "strictly increasing ML-DSA hint indices",
                "wrong order")
        hints.append(set(positions))
        start = end

    equal(bytes(D_OMEGA - start), encoded_h[start:D_OMEGA],
          "ML-DSA hint padding")
    require(sum(map(len, hints)) <= D_OMEGA,
            f"at most {D_OMEGA} ML-DSA hints",
            sum(map(len, hints)))

    return challenge, z, hints


def dsa_decompose(x):
    x %= DQ
    alpha = 2 * D_GAMMA2
    high = (x + D_GAMMA2 - 1) // alpha
    low = x - high * alpha

    if high == 16:
        high = 0
        low = x - DQ

    return high, low


def dsa_use_hint(hint, x):
    high, low = dsa_decompose(x)
    if not hint:
        return high
    if low > 0:
        return (high + 1) % 16
    return (high - 1) % 16


def dsa_verify(pk, message, signature):
    # Pure ML-DSA, empty context.
    size(pk, 2592)
    rho = pk[:32]
    t1 = unpack_vec(pk[32:], D_K, 10)
    challenge, z, hints = dsa_decode_signature(signature)

    norm = max(abs(x) for p in z for x in p)
    require(norm < D_GAMMA1 - D_BETA,
            f"norm of z below {D_GAMMA1 - D_BETA}", norm)

    tr = shake(pk, 64)
    mu = shake(tr + b"\x00\x00" + message, 64)
    c = dsa_sample_in_ball(challenge)
    chat = ntt(c, DQ)
    zhat = [ntt(p, DQ) for p in z]
    matrix = dsa_matrix(rho)

    w1 = []
    for i in range(D_K):
        az = dsa_dot(matrix[i], zhat)
        scaled_t1 = ntt([x << D_D for x in t1[i]], DQ)
        difference = [
            (a - b_ * c_) % DQ
            for a, b_, c_ in zip(az, chat, scaled_t1)
        ]
        w = invntt(difference, DQ)
        w1.append([
            dsa_use_hint(j in hints[i], value)
            for j, value in enumerate(w)
        ])

    expected = shake(mu + pack_vec(w1, 4), 64)
    equal(expected, challenge, "ML-DSA-87 challenge")
    return True


# ----------------------------------------------------------------------
# Identity and safety code
# ----------------------------------------------------------------------

@lru_cache(maxsize=16)
def identity_public(seed):
    size(seed, 32)
    salt = PREFIX + b"seed"

    for i in range(256):
        candidate = kdf(
            salt, seed, PREFIX + b"id/p384" + U(i), 48
        )
        if 0 < I(candidate) < ORDER:
            ec_pk = public_bytes(private_key(candidate))
            break
    else:
        raise Mismatch(
            "expected a valid P-384 scalar, "
            "got 256 rejected candidates"
        )

    dsa_seed = kdf(
        salt, seed, PREFIX + b"id/ml-dsa-87\x00", 48
    )[:32]
    dsa_pk, _ = dsa_keygen(dsa_seed)
    return size(ec_pk + dsa_pk, 2689)


def fingerprint(pk):
    return H(PREFIX + b"identity" + size(pk, 2689))


def safety_code(seed_a, seed_b):
    fp_a = fingerprint(identity_public(seed_a))
    fp_b = fingerprint(identity_public(seed_b))
    first, second = sorted((fp_a, fp_b))
    digest = H512(PREFIX + b"safety" + first + second)
    return " ".join(
        f"{I(digest[5*i:5*i+5]) % 100000:05d}"
        for i in range(12)
    )


def verify_identity(v):
    # The input is a seed.
    fields(v, "seed words public fingerprint")
    check(
        "identity.words",
        lambda: equal(
            mnemonic(fixed(v["seed"], 32)).encode("ascii"),
            v["words"].encode("ascii"),
            "BIP-39 mnemonic",
        ),
    )
    check(
        "identity.public",
        lambda: equal(
            identity_public(fixed(v["seed"], 32)),
            B(v["public"]),
            "IDPK",
        ),
    )
    check(
        "identity.public.p384",
        lambda: public_key(fixed(v["public"], 2689)[:97]),
    )
    check(
        "identity.fingerprint",
        lambda: equal(
            fingerprint(identity_public(fixed(v["seed"], 32))),
            B(v["fingerprint"]),
            "FP from the seed",
        ),
    )
    check(
        "identity.fingerprint_from_public",
        lambda: equal(
            fingerprint(B(v["public"])),
            B(v["fingerprint"]),
            "FP from the recorded IDPK",
        ),
    )


def verify_safety(v):
    # The input is a pair of seeds.
    fields(v, "seeds code")
    seeds = v["seeds"]
    require(isinstance(seeds, list), "a list of seeds", type(seeds).__name__)
    equal(2, len(seeds), "number of seeds")
    a, b_ = (fixed(s, 32) for s in seeds)
    check(
        "safety_code.code",
        lambda: equal(safety_code(a, b_), v["code"]),
    )
    check(
        "safety_code.symmetry",
        lambda: equal(safety_code(b_, a), v["code"]),
    )


# ----------------------------------------------------------------------
# Queues, envelopes and fragments
# ----------------------------------------------------------------------

def service_address(seed):
    # The service_seed input is an already derived Ed25519 seed (§6.2).
    key = ed25519.Ed25519PrivateKey.from_private_bytes(size(seed, 32))
    return key.public_key().public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )


def queue_token(secret, at):
    return exp(size(secret, 32), NETWORK + b"tok" + size(at, 32), 32)


def queue_errand(secret, at):
    size(secret, 32)
    size(at, 32)
    hint = exp(secret, NETWORK + b"errand/hint" + at, 32)
    key = exp(secret, NETWORK + b"errand/key" + at, 32)
    return pad(hint, 48), key


def verify_queue(v):
    # The inputs are secret (Q) and service_seed.
    fields(v, "service_seed service secret token errand_key errand_hint")
    secret = fixed(v["secret"], 32)
    at = service_address(B(v["service_seed"]))
    hint, key = queue_errand(secret, at)
    check("queue.service", equal, at, B(v["service"]))
    check("queue.token", equal, queue_token(secret, at), B(v["token"]))
    check("queue.errand_hint", equal, hint, B(v["errand_hint"]))
    check("queue.errand_key", equal, key, B(v["errand_key"]))


def envelope_key(secret, salt):
    # Clarification: the secret field is read as Q, not as an already derived Kenv.
    kenv = exp(size(secret, 32), PREFIX + b"envkey", 32)
    return kdf(size(salt, 24), kenv, PREFIX + b"env", 32)


def seal_envelope(secret, salt, plain):
    key = envelope_key(secret, salt)
    return salt + seal(key, size(plain, 2728))


def open_envelope(secret, envelope):
    size(envelope, 2768)
    salt = envelope[:24]
    key = envelope_key(secret, salt)
    return size(open_aead(key, envelope[24:]), 2728)


def verify_envelope(v):
    # The inputs are secret (Q), salt and an arbitrary plain block.
    fields(v, "plain salt sealed secret")
    check(
        "envelope.length",
        lambda: size(B(v["sealed"]), 2768),
    )
    check(
        "envelope.salt",
        lambda: equal(fixed(v["salt"], 24), B(v["sealed"])[:24]),
    )
    check(
        "envelope.seal",
        lambda: equal(
            seal_envelope(B(v["secret"]), B(v["salt"]), B(v["plain"])),
            B(v["sealed"]),
        ),
    )
    check(
        "envelope.open",
        lambda: equal(
            B(v["plain"]),
            open_envelope(B(v["secret"]), B(v["sealed"])),
        ),
    )


def make_fragments(message, step):
    require(step in (1, 2, 3), "handshake step 1–3", step)
    count = (len(message) + 2713) // 2714
    require(1 <= count <= 8, "1 to 8 fragments", count)
    assembly = H(message)[:8]
    result = []

    for index in range(count):
        data = message[index * 2714:(index + 1) * 2714]
        header = (
            b"\x02" + U(step) + assembly
            + U(index) + U(count) + U(len(data), 2)
        )
        result.append(pad(header + data, 2728))

    return result


def parse_fragment(raw):
    r = Reader(size(raw, 2728))
    equal(2, r.uint(), "fragment kind")
    step = r.uint()
    require(step in (1, 2, 3), "handshake step 1–3", step)
    assembly = r.take(8)
    index = r.uint()
    count = r.uint()
    require(1 <= count <= 8, "1 to 8 fragments", count)
    require(index < count, f"number below {count}", index)
    data = r.var(2)
    if index + 1 < count:
        size(data, 2714)
    return step, assembly, index, count, data


def reassemble_fragments(parts, step):
    require(1 <= len(parts) <= 8, "1 to 8 fragments", len(parts))
    chunks = {}
    assembly = None

    for raw in parts:
        s, digest, index, count, data = parse_fragment(raw)
        equal(step, s, "fragment step")
        equal(len(parts), count, "declared number of fragments")
        if assembly is None:
            assembly = digest
        equal(assembly, digest, "assembly id")
        require(index not in chunks, "a unique part number", index)
        chunks[index] = data

    message = b"".join(chunks[i] for i in range(len(parts)))
    equal(H(message)[:8], assembly, "hash of the assembled message")
    return message


def verify_fragments(v):
    # The inputs are message and step.
    fields(v, "message plain step")
    raw_parts = v["plain"]
    require(isinstance(raw_parts, list), "a list of parts", type(raw_parts).__name__)
    expected = check(
        "fragments.generate",
        lambda: make_fragments(B(v["message"]), v["step"]),
    )
    if expected is not None:
        check("fragments.count", equal, len(expected), len(raw_parts))
        for i in range(max(len(expected), len(raw_parts))):
            check(
                f"fragments.plain[{i}]",
                lambda i=i: equal(expected[i], B(raw_parts[i])),
            )

    for i, part in enumerate(raw_parts):
        check(
            f"fragments.parse[{i}]",
            lambda part=part: parse_fragment(B(part)),
        )

    check(
        "fragments.reassemble",
        lambda: equal(
            B(v["message"]),
            reassemble_fragments([B(p) for p in raw_parts], v["step"]),
        ),
    )


# ----------------------------------------------------------------------
# Addresses and message content
# ----------------------------------------------------------------------

def encode_var(data, width=1):
    return U(len(data), width) + data


def read_place(r):
    number = r.uint(4)
    flags = r.uint()
    require(flags in (1, 2, 3), "place flags 1, 2 or 3", flags)
    service = r.take(32) if flags & 1 else None
    mailbox = r.take(32) if flags & 2 else None
    ticket = r.take(48) if flags & 2 else None
    require(ticket != bytes(48), "a ticket not all zeros", ticket)
    return number, service, mailbox, ticket


def encode_place(place):
    number, service, mailbox, ticket = place
    flags = int(service is not None) + 2 * int(mailbox is not None)
    require(flags != 0, "at least one address", flags)
    equal(mailbox is None, ticket is None, "ticket together with the mailbox")
    raw = U(number, 4) + U(flags)
    if service is not None:
        raw += size(service, 32)
    if mailbox is not None:
        raw += size(mailbox, 32) + size(ticket, 48)
    return raw


EMOJI = [(0x2190, 0x23FF), (0x25A0, 0x27BF), (0x2900, 0x297F), (0x2B00, 0x2BFF), (0x1F000, 0x1FAFF)] + [
    (c, c) for c in (0xA9, 0xAE, 0x203C, 0x2049, 0x2122, 0x2139, 0x24C2, 0x3030, 0x303D, 0x3297, 0x3299)]
# ZWJ, the emoji variation selector and the tags of flags.
JOINERS = [(0x200D, 0x200D), (0xFE0F, 0xFE0F), (0xE0020, 0xE007F)]


def within(c, blocks):
    return any(a <= ord(c) <= b for a, b in blocks)


# The name of a set (§9.9).
WORD = "[A-Za-z0-9]+( [A-Za-z0-9]+)*"


def is_emoji(text):
    if re.fullmatch("[0-9#*]\ufe0f\u20e3", text):
        return True
    return (1 <= len(text) <= 10 and len(text.encode("utf-8")) <= 40
            and within(text[0], EMOJI) and all(within(c, EMOJI + JOINERS) for c in text))


# Invisible characters and characters that change the writing direction (§12).
UNSEEN = [(0x200B, 0x200F), (0x2028, 0x202E), (0x2060, 0x206F), (0xFEFF, 0xFEFF),
          (0xAD, 0xAD), (0x61C, 0x61C), (0x180E, 0x180E), (0xFFF9, 0xFFFB),
          # Letters and marks for which nothing is drawn.
          (0x34F, 0x34F), (0x115F, 0x1160), (0x17B4, 0x17B5), (0x2800, 0x2800),
          (0x3164, 0x3164), (0xFFA0, 0xFFA0), (0xE0000, 0xE007F)]


def drawn(text):
    # The marks that only choose how the sign before them looks are not seen by themselves.
    return any(not c.isspace() and not within(c, [(0x180B, 0x180F), (0xFE00, 0xFE0F), (0xE0100, 0xE01EF)]) for c in text)


def read_name(p):
    raw = p.take(p.uint())
    name = raw.decode("utf-8")
    require(0 < len(raw) <= 128 and drawn(name), "name of at most 128 bytes", len(raw))
    seen = all(unicodedata.category(c) != "Cc" and not within(c, UNSEEN) for c in name)
    require(seen, "name without invisible characters", raw.hex())
    return name


def encode_name(name):
    return encode_var(name.encode("utf-8"), 1)


def parse_roster(raw):
    p = Reader(raw)
    group, epoch, title, count = p.take(32), p.uint(4), read_name(p), p.uint()
    require(1 <= count <= 64, "1 to 64 members", count)
    members = [(p.take(48), p.uint(), read_name(p)) for _ in range(count)]
    prints = [m[0] for m in members]
    require(prints == sorted(set(prints)), "ascending fingerprints without repeats", prints)
    records = []
    while p.left():
        records.append((p.uint(), p.var()))
    return group, epoch, title, members, records


def encode_roster(parsed):
    group, epoch, title, members, records = parsed
    people = b"".join(size(fp, 48) + U(role) + encode_name(name) for fp, role, name in members)
    tail = b"".join(U(tag) + encode_var(value) for tag, value in records)
    return size(group, 32) + U(epoch, 4) + encode_name(title) + U(len(members)) + people + tail


def read_affair(p):
    action, group = p.uint(), p.take(32)
    if action in (1, 2):
        return action, group, (p.take(16), read_name(p))
    if action == 3:
        return action, group, p.take(16)
    if action == 4:
        return action, group, (p.take(48), p.take(p.left()))
    return action, group, p.take(p.left())


def encode_affair(data):
    action, group, rest = data
    if action in (1, 2):
        rest = size(rest[0], 16) + encode_name(rest[1])
    elif action == 4:
        rest = size(rest[0], 48) + rest[1]
    return U(action) + size(group, 32) + rest


def parse_content(raw):
    r = Reader(size(raw, 1025))
    kind = r.uint()
    message_id = r.take(16)
    timestamp = r.uint(8)
    payload = r.var(2)
    require(len(payload) <= 998, "at most 998 bytes of data", len(payload))
    # The recipient ignores the padding (§5). While generating we check all bytes.
    p = Reader(payload)
    data = read_body(kind, message_id, p)
    p.end()
    return kind, message_id, timestamp, data


def read_body(kind, message_id, p):
    if kind in (1, 21):
        part = p.uint()
        count = p.uint()
        text = p.take(p.left())
        # A character may be cut between two parts: only the whole text is UTF-8.
        if count == 1:
            text.decode("utf-8")
        require(part < count <= 16 and message_id[-1] == part and text,
                "a non-empty part, number below the count and equal to the end of id", (part, count))
        data = (part, count, text)
    elif kind == 2:
        require(p.left() % 16 == 0 and 0 < p.left() <= 62 * 16,
                "1 to 62 ids of 16 bytes", p.left())
        data = [p.take(16) for _ in range(p.left() // 16)]
    elif kind == 3:
        data = read_media(p)
        media, name = data[0], data[7].decode("utf-8")
        # A file, a sticker and a set are never for one viewing, and a place among attachments always is.
        require(media in (1, 2, 3, 4, 5, 7, 8, 0x81, 0x82, 0x83, 0x84, 0x86), "attachment kind", media)
        require(media in (5, 8) or not name, "a name only on a file or a set", name)
        require(len(data[7]) <= 120, "file name of at most 120 bytes", len(data[7]))
        length, ms, sides = data[2], data[4], data[5:7]
        if media == 7:
            require(length in (65536, 131072, 262144) and all(64 <= side <= 512 for side in sides) and (not ms or 40 <= ms <= 5000),
                    "a sticker of the table of §9.8", data)
        if media == 8:
            count = sides[0]
            require(1 <= count <= 30 and not sides[1] and not ms and re.fullmatch(WORD, name) and len(name) <= 16
                    and length in range(8192 + (count << 16), 8193 + (count << 18), 1 << 16), "a set of §9.9", data)
    elif kind == 4:
        data = None
    elif kind == 5:
        data = read_place(p)
    elif kind == 6:
        data = (p.uint(4), p.take(32))
    elif kind == 7:
        part, count = p.uint(), p.uint()
        require(part < count <= 16 and message_id[-1] == part and p.left() > 0,
                "number below the count and equal to the end of id", (part, count))
        data = (part, count, p.take(p.left()))
    elif kind == 8:
        head = (p.take(32), p.uint(4), p.take(48), p.uint())
        inner = head[3] if head[3] in (1, 3, 10, 12, 13, 16, 21, 22, 23, 24) else None
        data = head + (read_body(inner, message_id, p),)
    elif kind == 9:
        data = read_affair(p)
    elif kind == 10:
        seconds, inner = p.uint(4), p.uint()
        require(seconds != 0, "lifetime not 0", seconds)
        known = inner if inner in (1, 3, 13, 16, 19, 21, 24) else None
        data = (seconds, inner, read_body(known, message_id, p))
    elif kind == 11:
        data = (p.uint(4), p.uint(4))
    elif kind == 12:
        to, emoji = p.take(16), p.take(p.left()).decode("utf-8")
        require(not emoji or is_emoji(emoji), "an emoji or empty", emoji)
        data = (to, emoji)
    elif kind == 13:
        to, inner = p.take(16), p.uint()
        data = (to, inner, read_body(inner if inner in (1, 3, 16, 21, 24) else None, message_id, p))
    elif kind == 14:
        data = (p.uint(4), p.take(16))
    elif kind == 15:
        data = p.take(16)
    elif kind == 16:
        data = struct.unpack(">iiI", p.take(12))
        require(abs(data[0]) <= 900_000_000 and abs(data[1]) <= 1_800_000_000, "a place on Earth", data)
    elif kind == 17:
        data = read_media(p)
        require(data[0] in (1, 3, 4) and not data[7], "a story is a photo or a video", data[0])
    elif kind == 18:
        data = p.take(16)
    elif kind == 19:
        story, inner = p.take(16), p.uint()
        data = (story, inner, read_body(1 if inner & 0x7F == 1 else None, message_id, p))
    elif kind == 20:
        number, since = p.uint(4), p.uint(4)
        about, called = p.var(2).decode("utf-8"), p.var().decode("utf-8")
        photo = read_media(p) if p.left() else None
        require(photo is None or photo[0] == 1 and not photo[7], "a profile has only a photo", photo)
        data = (number, since, about, called, photo)
    elif kind == 22:
        data = (p.take(16), p.uint(4))
    elif kind == 23:
        data = (p.take(16), p.uint())
        require(data[1] in (0, 1), "pinned or taken off", data[1])
    elif kind == 24:
        data = (p.uint(), p.uint(), p.take(p.left()).decode("utf-8"))
        require(is_emoji(data[2]), "an emoji", data[2])
    else:
        data = p.take(p.left())
    return data


def read_media(p):
    return (p.uint(), p.take(32), p.uint(4), p.take(48), p.uint(4), p.uint(2), p.uint(2),
            p.take(p.left()))


def encode_media(data):
    media, key, length, digest, duration, width, height, name = data
    return (U(media) + size(key, 32) + U(length, 4) + size(digest, 48) + U(duration, 4)
            + U(width, 2) + U(height, 2) + name)


# Of these two at most stand over or under a letter, of all others four (§15).
MARKS = [(0x300, 0x36F), (0x483, 0x489), (0xE31, 0xE31), (0xE34, 0xE3A), (0xE47, 0xE4E),
         (0x1AB0, 0x1AFF), (0x1DC0, 0x1DFF), (0x20D0, 0x20FF), (0xFE20, 0xFE2F)]


def clean_about(text, most=64):
    before = text
    # Python counts the separators U+001C…U+001F as blanks, Unicode does not: there they are control characters.
    blank = lambda c: c.isspace() and not "\x1c" <= c <= "\x1f"
    text = "".join(" " if blank(c) else c for c in text)
    text = "".join(c for c in text if unicodedata.category(c) != "Cc" and not within(c, UNSEEN))
    line, marks = "", 0
    for c in unicodedata.normalize("NFC", text):
        marks = marks + 1 if unicodedata.category(c)[0] == "M" else 0
        if marks <= (2 if within(c, MARKS) else 4):
            line += c
    line = re.sub(" +", " ", line).lstrip(" ")[:most].rstrip(" ")
    line = line if drawn(line) else ""
    # A mark that was thrown out may have kept others apart: they change places then.
    return line if line == before else clean_about(line, most)


def clean_name(text):
    # The signs of a verified contact are not for the person to put there (§15.4).
    return clean_about(re.sub("[\U0001F50F-\U0001F513\U0001F6E1\u2611\u2705\u2713\u2714][\ufe00-\ufe0f]*", "", text), 16)


def encode_content(parsed):
    kind, message_id, timestamp, data = parsed
    return pad(
        U(kind) + size(message_id, 16) + U(timestamp, 8)
        + encode_var(encode_body(kind, data), 2),
        1025,
    )


def encode_body(kind, data):
    if kind in (1, 21):
        part, count, text = data
        payload = U(part) + U(count) + text
    elif kind == 2:
        payload = b"".join(size(x, 16) for x in data)
    elif kind == 3:
        payload = encode_media(data)
    elif kind == 4:
        payload = b""
    elif kind == 5:
        payload = encode_place(data)
    elif kind == 6:
        payload = U(data[0], 4) + size(data[1], 32)
    elif kind == 7:
        payload = U(data[0]) + U(data[1]) + data[2]
    elif kind == 8:
        group, epoch, digest, inner, body = data
        payload = size(group, 32) + U(epoch, 4) + size(digest, 48) + U(inner) + encode_body(inner, body)
    elif kind == 9:
        payload = encode_affair(data)
    elif kind == 10:
        seconds, inner, body = data
        payload = U(seconds, 4) + U(inner) + encode_body(inner, body)
    elif kind == 11:
        payload = U(data[0], 4) + U(data[1], 4)
    elif kind == 12:
        payload = size(data[0], 16) + data[1].encode("utf-8")
    elif kind == 13:
        payload = size(data[0], 16) + U(data[1]) + encode_body(data[1], data[2])
    elif kind == 14:
        payload = U(data[0], 4) + size(data[1], 16)
    elif kind == 15:
        payload = size(data, 16)
    elif kind == 16:
        payload = struct.pack(">iiI", *data)
    elif kind == 17:
        payload = encode_media(data)
    elif kind == 18:
        payload = size(data, 16)
    elif kind == 19:
        payload = size(data[0], 16) + U(data[1]) + encode_body(data[1] & 0x7F, data[2])
    elif kind == 22:
        payload = size(data[0], 16) + U(data[1], 4)
    elif kind == 23:
        payload = size(data[0], 16) + U(data[1])
    elif kind == 24:
        payload = U(data[0]) + U(data[1]) + data[2].encode("utf-8")
    elif kind == 20:
        number, since, about, called, photo = data
        payload = (U(number, 4) + U(since, 4) + encode_var(about.encode("utf-8"), 2) + encode_var(called.encode("utf-8"))
                   + (encode_media(photo) if photo else b""))
    else:
        payload = data
    return payload


CONTENT_TYPES = {
    "text": 1,
    "received": 2,
    "photo": 3,
    "voice": 3,
    "voice_once": 3,
    "file": 3,
    "spot_once": 3,
    "reply": 13,
    "met": 14,
    "enough": 15,
    "spot": 16,
    "place_direct": 5,
    "place_mailbox": 5,
    "place_both": 5,
    "queue": 6,
    "roster": 7,
    "group_text": 8,
    "group_voice": 8,
    "group_invite": 9,
    "group_accept": 9,
    "group_leave": 9,
    "group_introduce": 9,
    "group_ask": 9,
    "fading_text": 10,
    "timer": 11,
    "reaction": 12,
    "reaction_removed": 12,
    "group_fading_text": 8,
    "story": 17,
    "watched": 18,
    "answer": 19,
    "answer_reaction": 19,
    "fading_answer": 10,
    "profile": 20,
    "profile_without_photo": 20,
    "list": 21,
    "ticks": 22,
    "pin": 23,
    "unpin": 8,
    "sticker": 10,
    "sticker_of_others": 3,
    "set": 3,
}


def verify_letter(v):
    # Replies and reactions name a letter by its author and its id: the sender chooses the id.
    fields(v, "author id tag")
    check("letter.tag", equal, H(PREFIX + b"letter" + fixed(v["author"], 48) + fixed(v["id"], 16))[:16], B(v["tag"]))
    return B(v["id"]), B(v["tag"])


def verify_one_content(name, value, queue, mailbox, both, letter):
    prefix = f"content.{name}"
    raw = B(value)
    parsed = check(prefix + ".parse", parse_content, raw)
    if parsed is None:
        return

    kind, message_id, _, data = parsed

    check(
        prefix + ".roundtrip",
        lambda: equal(raw, encode_content(parsed)),
    )

    check(prefix + ".type", equal, CONTENT_TYPES[name], kind)

    if kind == 1:
        part, count, text = data
        check(
            prefix + ".parts",
            require, 1 <= count <= 16 and part < count,
            "0 ≤ number < count of parts ≤ 16", (part, count),
        )
        check(prefix + ".id_part", equal, part, message_id[-1])
        check(
            prefix + ".utf8_length",
            require, len(text) <= 996,
            "at most 996 bytes of UTF-8", len(text),
        )
    elif kind == 2:
        check(
            prefix + ".count",
            require, len(data) <= 62, "at most 62 ids", len(data),
        )
    elif kind == 3:
        media, _, length, _, duration, width, height, title = data
        kinds = {"photo": 1, "voice": 2, "voice_once": 0x82, "file": 5, "spot_once": 0x86,
                 "sticker_of_others": 7, "set": 8}
        if name in kinds:
            check(prefix + ".media_type", equal, kinds[name], media)
            check(prefix + ".title", equal, {"file": "отчёт.pdf", "set": "Black cat"}.get(name, ""), title.decode("utf-8"))
        media &= 0x7F
        check(
            prefix + ".file_size",
            require, length <= {3: 256 << 20, 4: 256 << 20, 5: 256 << 20, 8: 8192 + (30 << 18)}.get(media, 2 << 20),
            "size up to 2 MiB, video and file up to 256, set up to 7 872 512 bytes", length,
        )
        if media == 1:
            check(
                prefix + ".dimensions",
                require, width <= 2048 and height <= 2048,
                "photo dimensions up to 2048", (width, height),
            )
        if media == 2:
            check(
                prefix + ".duration",
                require, duration <= 300000,
                "duration up to 300000 ms", duration,
            )
    elif kind == 5:
        number, _, address, _ = both
        service = B(queue["service"]) if name != "place_mailbox" else None
        box = address if name != "place_direct" else None
        ticket = B(mailbox["ticket"]) if box is not None else None
        check(prefix + ".place", equal, (number, service, box, ticket), data)
    elif kind == 6:
        check(prefix + ".secret", equal, B(queue["secret"]), data[1])
    elif kind == 16:
        check(prefix + ".place", equal, (-338567844, 1512152967, 12), data)
    elif kind == 17:
        check(prefix + ".media", equal, (3, 60000), (data[0], data[4]))
        check(prefix + ".file_size", require, data[2] <= 8 * 1024 * 1024 and data[4] <= 61000,
              "up to 8 MiB and 61 s", data[2])
    elif kind == 20:
        number, since, about, called, photo = data
        check(prefix + ".data", equal, ("Вперёд и вверх", 9), (about, number - since))
        check(prefix + ".clean", equal, about, clean_about(about))
        check(prefix + ".name", equal, ("Анна" if name == "profile" else "", called), (called, clean_name(called)))
        check(prefix + ".photo", equal, name == "profile", photo is not None)
    elif kind == 21:
        check(prefix + ".data", equal, (0, 1, "Купить\nмолоко\nхлеб".encode()), data)
    elif name == "unpin":
        check(prefix + ".data", equal, (23, (letter[1], 0)), data[3:])
    elif kind in (10, 11, 12, 13, 18, 19, 22, 23):
        to, tag = letter
        line = (1, 3, "привет".encode())
        check(prefix + ".data", equal, {
            "fading_text": (86400, 1, (1, 3, "привет".encode())), "timer": (7, 86400),
            "reaction": (tag, "\N{THUMBS UP SIGN}"), "reaction_removed": (tag, ""),
            "reply": (tag, 1, line), "watched": to, "answer": (to, 1, line), "fading_answer": (86400, 19, (to, 1, line)),
            "ticks": (tag, 1 << 31 | 2), "pin": (tag, 1), "sticker": (86400, 24, (1, 11, "1\ufe0f\u20e3")),
            "answer_reaction": (to, 0x81, (0, 1, "\N{FIRE}".encode())),
        }[name], data)


def verify_content(v, queue, mailbox, letter):
    fields(v, CONTENT_TYPES)
    # The inputs are id, time, numbers, mailbox address and the data of the text, receipts and attachments.
    both = parse_content(B(v["place_both"]))[3]
    for name in CONTENT_TYPES:
        check(f"content.{name}", verify_one_content,
              name, v[name], queue, mailbox, both, letter, group=True)
    return both[2]


def verify_about(v):
    require(len(v) == 9, "nine samples", len(v))
    for i, (raw, shown) in enumerate(v):
        check(f"about.{i}", equal, clean_about(raw), shown)


def verify_names(f):
    require(len(f) == 5, "five samples", len(f))
    for i, (raw, shown) in enumerate(f):
        check(f"names.{i}", equal, clean_name(raw), shown)


def verify_group(v, content, identity):
    fields(v, "leader salt id roster roster_with_timer roster_hash")
    leader, salt, group, raw = (B(v[x]) for x in ("leader", "salt", "id", "roster"))
    check("group.leader", equal, B(identity["fingerprint"]), leader)
    check("group.id", equal, H(b"msgr/v1/group" + size(leader, 48) + size(salt, 8))[:24] + salt, group)
    check("group.roster_hash", equal, H(raw), B(v["roster_hash"]))
    roster = parse_roster(raw)
    check("group.roster_roundtrip", lambda: equal(raw, encode_roster(roster)))
    check("group.roster_id", equal, group, roster[0])
    leaders = [fp for fp, role, _ in roster[3] if role == 1]
    check("group.one_leader", equal, [leader], leaders)
    body = {name: parse_content(B(content[name]))[3] for name in content}
    check("group.list_letter", equal, (0, 1, raw), body["roster"])
    timer = [(1, U(body["timer"][1], 4))]
    check("group.roster_with_timer", lambda: equal((*roster[:4], timer), parse_roster(B(v["roster_with_timer"]))))
    for name in ("text", "voice", "fading_text"):
        head = (group, roster[1], H(raw), CONTENT_TYPES[name])
        check(f"group.group_{name}", equal, (*head, body[name]), body[f"group_{name}"])
    for action, name in enumerate(("invite", "accept", "leave", "introduce"), 1):
        check(f"group.{name}", equal, (action, group), body[f"group_{name}"][:2])
    other = next(fp for fp, role, _ in roster[3] if role == 0)
    peer, invite = body["group_introduce"][2]
    check("group.introduce_invite", equal, peer, parse_invite(invite)[1])
    check("group.ask", equal, (4, group, (other, b"")), body["group_ask"])


# ----------------------------------------------------------------------
# Invitation and mailbox
# ----------------------------------------------------------------------

def b64url(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode("ascii")


def decode_link(link, prefix):
    require(isinstance(link, str) and link.startswith(prefix),
            f"prefix {prefix!r}", "another prefix")
    encoded = link[len(prefix):]
    require(re.fullmatch(r"[A-Za-z0-9_-]+", encoded) is not None,
            "base64url without padding", "wrong alphabet")
    raw = base64.b64decode(
        encoded + "=" * (-len(encoded) % 4),
        altchars=b"-_",
        validate=True,
    )
    equal(True, b64url(raw) == encoded, "canonical base64url")
    require(len(raw) >= 4, "at least 4 bytes", len(raw))
    return raw


def encode_link(prefix, data):
    return prefix + b64url(data + H(data)[:4])


def link_body(link, prefix):
    raw = decode_link(link, prefix)
    equal(H(raw[:-4])[:4], raw[-4:], "link checksum")
    return raw[:-4]


def parse_invite(raw):
    r = Reader(raw)
    equal(2, r.uint(), "invitation version")
    secret, fp, day = r.take(32), r.take(48), r.uint(4)
    place = read_place(r)
    equal(0, place[0], "place number in the invitation")
    r.end()
    return secret, fp, day, place


def verify_invite(v, identity, queue, mailbox, address):
    fields(v, "link queue_from_inviter queue_to_inviter")
    link = re.sub(r"[ \r\n]", "", v["link"])
    # The link inputs are the secret, the day of creation and the choice of addresses.
    secret, fp, day, place = parse_invite(link_body(link, "msgr:2:"))
    check("invite.fingerprint", equal, B(identity["fingerprint"]), fp)
    if place[1] is not None:
        check("invite.service", equal, B(queue["service"]), place[1])
    if place[2] is not None:
        check("invite.mailbox", equal, address, place[2])
        check("invite.ticket", equal, B(mailbox["ticket"]), place[3])
    body = U(2) + secret + fp + U(day, 4) + encode_place(place)
    check("invite.roundtrip", equal, encode_link("msgr:2:", body), link)
    check("invite.queue_from_inviter", equal,
          exp(secret, PREFIX + b"invite/q/i2r", 32), B(v["queue_from_inviter"]))
    check("invite.queue_to_inviter", equal,
          exp(secret, PREFIX + b"invite/q/r2i", 32), B(v["queue_to_inviter"]))


def mailbox_pass(v):
    terms = U(v["until"], 4) + U(v["megabytes"], 4) + U(v["serial"], 8)
    return terms + exp(fixed(v["key"], 32), NETWORK + b"pass" + terms, 32)


def mailbox_ticket(access, writer):
    w = U(writer, 8)
    return access[:16] + w + exp(size(access, 48)[16:], NETWORK + b"ticket" + w, 24)


def mailbox_errand(ticket):
    hint = pad(size(ticket, 48)[:24], 48)
    return hint, exp(ticket, NETWORK + b"errand", 32)


def mailbox_link(address, access):
    return encode_link("msgrbox:1:", size(address, 32) + size(access, 48))


def parse_mailbox_link(link):
    raw = size(link_body(link, "msgrbox:1:"), 80)
    return raw[:32], raw[32:]


def verify_mailbox(v):
    # The inputs are key (B), until, megabytes, serial, writer and address.
    fields(v, "key until megabytes serial writer pass ticket hint errand_key address link")
    access = mailbox_pass(v)
    ticket = mailbox_ticket(access, v["writer"])
    hint, key = mailbox_errand(ticket)
    check("mailbox.pass", equal, access, B(v["pass"]))
    check("mailbox.ticket", equal, ticket, B(v["ticket"]))
    check("mailbox.hint", equal, hint, B(v["hint"]))
    check("mailbox.errand_key", equal, key, B(v["errand_key"]))
    check("mailbox.link", equal, mailbox_link(B(v["address"]), access), v["link"])


def verify_attachment(v, mailbox):
    # The inputs are key, service, index and a file of the form "07 × 20000".
    fields(v, "key file index service id mailbox_id sealed_hash")
    key, index = fixed(v["key"], 32), v["index"]
    byte, length = v["file"].split(" × ")
    file = bytes.fromhex(byte) * int(length)
    total = -(-len(file) // 16384)
    plain = pad(file[index * 16384:][:16384], 16384)
    sealed = seal(exp(key, b"msgr/v1/chunk/key" + U(index, 2), 32), plain, U(index, 2) + U(total, 2))
    check("attachment.id", equal, chunk_id(key, B(v["service"])), B(v["id"]))
    check("attachment.mailbox_id", equal,
          mailbox_chunk_id(key, B(mailbox["address"]), B(mailbox["ticket"])), B(v["mailbox_id"]))
    check("attachment.sealed", equal, H(sealed), B(v["sealed_hash"]))


# ----------------------------------------------------------------------
# Request and reply frames
# ----------------------------------------------------------------------

S, L = 2988, 16932
OPERATIONS = {
    "put":        (1, S, S),
    "poll":       (2, S, S),
    "chunk_put":  (3, L, S),
    "chunk_get":  (4, S, L),
    "chunk_drop": (5, S, S),
    "fetch":      (6, S, S),
    "story_put":  (9, L, S),
    "story_get":  (10, S, L),
    "story_drop": (11, S, S),
    "mark":       (12, S, L),
}


def chunk_id(key, at):
    return exp(size(key, 32), NETWORK + b"chunk/id" + size(at, 32), 32)


def mailbox_chunk_id(key, at, ticket):
    return exp(size(key, 32), NETWORK + b"chunk/id" + size(at, 32) + size(ticket, 48)[:16], 32)


def request_frame(name, body):
    code, length, _ = OPERATIONS[name]
    return pad(U(code) + body, length)


def response_frame(name, status, data=b""):
    require(status in (0, 1, 2), "status 0, 1 or 2", status)
    length = OPERATIONS[name][2]
    if status == 1:
        require(name in ("poll", "fetch", "chunk_get", "story_get"), "a read operation", name)
        size(data, 16400 if name.endswith("_get") else 2768)
    else:
        size(data, 0)
    return pad(U(status) + data, length)


def fetch_body(access, ack_wait, born, blocked):
    require(isinstance(blocked, list) and len(blocked) <= 256,
            "a list of up to 256 blocked numbers", blocked)
    return (size(access, 48) + size(ack_wait, 10) + size(born, 8) + U(len(blocked), 2)
            + b"".join(U(w, 8) for w in blocked))


def verify_store(v, queue, mailbox, words):
    fields(v, "envelope record_id chunk chunk_id index count ack wait blocked "
              "born owner_ticket requests")
    fields(v["requests"], OPERATIONS)
    at = service_address(B(queue["service_seed"]))
    token = queue_token(B(queue["secret"]), at)
    access = mailbox_pass(mailbox)
    ticket = mailbox_ticket(access, mailbox["writer"])
    # The envelope, the part ciphertext, its name and number, ack, wait and blocked are inputs.
    envelope = fixed(v["envelope"], 2768)
    chunk = fixed(v["chunk"], 16400)
    name = fixed(v["chunk_id"], 32)
    index = U(v["index"], 2)
    require(v["index"] < v["count"] <= 128, "part number of a file up to 2 MiB", v["index"])
    ack_wait = fixed(v["ack"], 8) + U(v["wait"], 2)
    check("store.record_id", equal, H(envelope)[:8], B(v["record_id"]))
    # The owner's own tickets have the number zero, and a story is asked for by the name of the pass.
    own = mailbox_ticket(access, 0)
    check("store.owner_ticket", equal, own, B(v["owner_ticket"]))
    bodies = {
        "put": ticket + token + envelope,
        "poll": token + ack_wait,
        "chunk_put": ticket + name + index + U(v["count"], 2) + chunk,
        "chunk_get": name + index,
        "chunk_drop": name,
        "fetch": fetch_body(access, ack_wait, B(v["born"]), v["blocked"]),
        "story_put": own + name + index + U(v["count"], 2) + B(v["born"]) + chunk,
        "story_get": access[:16] + name + index,
        "story_drop": own + name,
        "mark": name + bytes([28]) * 12 + B(words["sealed"]),
    }
    for op, body in bodies.items():
        entry = v["requests"][op]
        fields(entry, "sha384 sizes")
        frame = request_frame(op, body)
        response = response_frame(op, 0)
        prefix = "store.requests." + op
        check(prefix + ".sizes", equal, [len(frame), len(response)], entry["sizes"])
        check(prefix + ".sha384", equal, H(frame), B(entry["sha384"]))


# ----------------------------------------------------------------------
# Errands (SEALED)
# ----------------------------------------------------------------------

def seal_request(hint, key, nonce, timestamp, request):
    require(request and 1 <= request[0] <= 6, "an ordinary request", request[:1])
    length = L if request[0] == 3 else S
    code = 8 if length == L else 7
    plain = U(timestamp, 4) + size(request, length)
    return U(code) + size(hint, 48) + nonce + seal(key, plain, hint, nonce)


def open_request(hint, key, frame, now):
    r = Reader(frame)
    code = r.uint()
    require(code in (7, 8), "SEALED code 7 or 8", code)
    size(frame, 3069 if code == 7 else 17013)
    equal(size(hint, 48), r.take(48), "SEALED hint")
    nonce = r.take(12)
    plain = open_aead(key, r.take(r.left()), hint, nonce)
    timestamp = I(plain[:4])
    require(abs(now - timestamp) <= 2 * 86400,
            "a difference of at most two days", now - timestamp)
    request = plain[4:]
    require(1 <= request[0] <= 6, "an ordinary request", request[0])
    equal(8 if request[0] == 3 else 7, code, "SEALED code by the request size")
    return nonce, timestamp, request


def reply_key(key, nonce):
    return exp(size(key, 32), NETWORK + b"errand/reply" + size(nonce, 12), 32)


def verify_errand(v, queue, store):
    fields(v, "chunk frame hint key nonce reply request time")
    at = service_address(B(queue["service_seed"]))
    hint, key = queue_errand(B(queue["secret"]), at)
    check("errand.hint", equal, hint, B(v["hint"]))
    check("errand.key", equal, key, B(v["key"]))
    # The inputs are the time, the random nonces and the part number inside CHUNK_GET.
    now = v["time"]
    nonce = fixed(v["nonce"], 12)
    request = fixed(v["request"], S)
    r = Reader(request)
    equal(4, r.uint(), "CHUNK_GET code")
    equal(fixed(store["chunk_id"], 32), r.take(32), "part name")
    index = r.uint(2)
    require(index < 128, "part number of a file up to 2 MiB", index)
    body = B(store["chunk_id"]) + U(index, 2)
    check("errand.request", equal, request_frame("chunk_get", body), request)
    frame = B(v["frame"])
    check("errand.frame", equal, seal_request(hint, key, nonce, now, request), frame)
    opened = check("errand.open", open_request, hint, key, frame, now)
    if opened is not None:
        check("errand.nonce", equal, nonce, opened[0])
        check("errand.time", equal, now, opened[1])
        check("errand.inner", equal, request, opened[2])

    chunk = fixed(v["chunk"], 16400)
    check("errand.chunk", equal, B(store["chunk"]), chunk)
    response = response_frame("chunk_get", 1, chunk)
    reply = fixed(v["reply"], 16960)
    k = reply_key(key, nonce)
    check("errand.reply.open", lambda: equal(
        response, open_aead(k, reply[12:], nonce=reply[:12])))
    check("errand.reply.seal", equal,
          reply[:12] + seal(k, response, nonce=reply[:12]), reply)


def network_self_check(address, mailbox, content):
    # There is no separate SEALED L vector.
    access = mailbox_pass(mailbox)
    link = mailbox_link(address, access)
    equal((address, access), parse_mailbox_link(link), "mailbox link")
    damaged = address + access + bytes(x ^ 1 for x in H(address + access)[:4])
    refuses(parse_mailbox_link, "msgrbox:1:" + b64url(damaged))
    file_key = parse_content(B(content["photo"]))[3][1]
    ticket = mailbox_ticket(access, mailbox["writer"])
    name = mailbox_chunk_id(file_key, address, ticket)
    # Independent check of EXP against RFC 5869, only the first block is needed.
    prk = hmac.digest(b"", file_key, "sha512")
    info = b"msgr/v2/chunk/id" + address + ticket[:16]
    equal(hmac.digest(prk, info + b"\x01", "sha512")[:32], name, "part name")
    hint, key = mailbox_errand(ticket)
    request = request_frame("chunk_put", ticket + name + U(0, 2) + U(1, 2) + bytes(16400))
    nonce = bytes(12)
    frame = seal_request(hint, key, nonce, 0, request)
    equal((nonce, 0, request), open_request(hint, key, frame, 2 * 86400))
    refuses(lambda t: open_request(hint, key, frame, t), 2 * 86400 + 1)
    k = reply_key(key, nonce)
    response = response_frame("chunk_put", 0)
    reply = nonce + seal(k, response, nonce=nonce)
    size(reply, 3016)
    equal(response, open_aead(k, reply[12:], nonce=reply[:12]))


# ----------------------------------------------------------------------
# Prekeys and hybrid signatures
# ----------------------------------------------------------------------

def parse_prekey(raw):
    r = Reader(size(raw, 9083))
    result = {
        "version": r.uint(),
        "role": r.uint(),
        "time": r.uint(4),
        "idpk": r.take(2689),
        "x": r.take(97),
        "ek": r.take(1568),
    }
    result["signed"] = raw[:r.pos]
    result["ecdsa"] = r.take(96)
    result["mldsa"] = r.take(4627)
    r.end()
    return result


def signature_message(context, message):
    return PREFIX + b"sig/" + context + b"\x00" + message


def verify_ecdsa(pk, message, signature):
    size(signature, 96)
    r = I(signature[:48])
    s = I(signature[48:])
    require(0 < r < ORDER and 0 < s < ORDER,
            "valid ECDSA r and s", "scalar out of range")
    der = utils.encode_dss_signature(r, s)
    public_key(pk).verify(der, message, ec.ECDSA(hashes.SHA384()))
    return True


def verify_prekey(name, raw, role, now, seed=None, local=None):
    p = check(name + ".parse", parse_prekey, raw)
    if p is None:
        return None

    check(name + ".version", equal, 1, p["version"])
    check(name + ".role", equal, role, p["role"])

    age = now - p["time"]
    check(
        name + ".age",
        require, -86400 <= age <= 8 * 86400,
        "age from −86400 to 691200 seconds", age,
    )

    check(name + ".identity_point", public_key, p["idpk"][:97])
    check(name + ".exchange_point", public_key, p["x"])
    check(name + ".kem_ek", kem_check_ek, p["ek"])

    if seed is not None:
        check(
            name + ".identity",
            lambda: equal(identity_public(seed), p["idpk"]),
        )
        check(
            name + ".fingerprint",
            lambda: equal(
                fingerprint(identity_public(seed)),
                fingerprint(p["idpk"]),
            ),
        )

    message = signature_message(b"prekey", p["signed"])
    check(
        name + ".ecdsa",
        verify_ecdsa, p["idpk"][:97], message, p["ecdsa"],
    )
    check(
        name + ".mldsa87",
        dsa_verify, p["idpk"][97:], message, p["mldsa"],
    )

    if local is not None:
        check(
            name + ".private_x",
            lambda: equal(
                public_bytes(private_key(B(local["x"]))),
                p["x"],
            ),
        )
        check(
            name + ".private_dk",
            lambda: equal(
                p["ek"], kem_check_dk(B(local["dk"])),
            ),
        )

    return p


# ----------------------------------------------------------------------
# Handshake
# ----------------------------------------------------------------------

def split_message2(raw):
    size(raw, 10764)
    return raw[:1568], raw[1568:1665], raw[1665:]


def split_message3(raw):
    size(raw, 1681)
    return raw[:1568], raw[1568:]


def handshake_t1(prekey_i, ct1, xr):
    return H512(
        PREFIX + b"hs1"
        + size(prekey_i, 9083)
        + size(ct1, 1568)
        + size(xr, 97)
    )


def handshake_keys1(secret, dh, ss1, t1):
    raw = kdf(
        size(secret, 32),
        size(dh, 48) + size(ss1, 32),
        PREFIX + b"hs/1" + size(t1, 64),
        64,
    )
    return raw[:32], raw[32:]


def handshake_keys2(ck1, ss2, t1, prekey_r, ct2):
    t2 = H512(
        PREFIX + b"hs2"
        + size(t1, 64)
        + size(prekey_r, 9083)
        + size(ct2, 1568)
    )
    raw = kdf(
        size(ck1, 32),
        size(ss2, 32),
        PREFIX + b"hs/2" + t2,
        160,
    )
    return {
        "t2": t2,
        "sk": raw[:32],
        "k2": raw[32:64],
        "qri": raw[64:96],
        "qir": raw[96:128],
        "renew": raw[128:160],
    }


def handshake_r_step2(h):
    # R receives P_I and builds message 2.
    pending = h["invitee_pending"]
    local_r = pending["prekey"]
    pi = fixed(h["message1"], 9083)
    p_i = parse_prekey(pi)
    ct1, _, _ = split_message2(B(h["message2"]))

    xr_secret = fixed(local_r["x"], 48)
    xr = public_bytes(private_key(xr_secret))
    dh = ecdh(xr_secret, p_i["x"])

    ss1 = kem_reconstruct_encaps(
        p_i["ek"], B(h["inviter_prekey"]["dk"]), ct1
    )
    t1 = handshake_t1(pi, ct1, xr)
    ck1, k1 = handshake_keys1(B(h["secret"]), dh, ss1, t1)
    pr = fixed(local_r["public"], 9083)
    message2 = ct1 + xr + seal(k1, pr, t1)

    return {
        "dh": dh, "ss1": ss1, "t1": t1,
        "ck1": ck1, "k1": k1, "xr": xr,
        "pr": pr, "message2": message2,
    }


def handshake_i_step2(h):
    # I processes the received message 2 with its private key.
    local_i = h["inviter_prekey"]
    pi = fixed(local_i["public"], 9083)
    ct1, xr, ciphertext = split_message2(B(h["message2"]))

    dh = ecdh(fixed(local_i["x"], 48), xr)
    ss1 = kem_decaps(B(local_i["dk"]), ct1)
    t1 = handshake_t1(pi, ct1, xr)
    ck1, k1 = handshake_keys1(B(h["secret"]), dh, ss1, t1)
    pr = size(open_aead(k1, ciphertext, t1), 9083)

    return {
        "dh": dh, "ss1": ss1, "t1": t1,
        "ck1": ck1, "k1": k1, "xr": xr, "pr": pr,
    }


def handshake_i_step3(h, state_i):
    # I encapsulates the secret to R's public key.
    ct2, _ = split_message3(B(h["message3"]))
    pr = state_i["pr"]
    p_r = parse_prekey(pr)
    dk_r = B(h["invitee_pending"]["prekey"]["dk"])

    ss2 = kem_reconstruct_encaps(p_r["ek"], dk_r, ct2)
    result = handshake_keys2(
        state_i["ck1"], ss2, state_i["t1"], pr, ct2
    )
    result["ss2"] = ss2
    result["ct2"] = ct2
    return result


def handshake_r_step3(h):
    # R finishes the handshake directly from the saved pending.
    pending = h["invitee_pending"]
    local_r = pending["prekey"]
    ct2, ciphertext = split_message3(B(h["message3"]))

    ss2 = kem_decaps(B(local_r["dk"]), ct2)
    result = handshake_keys2(
        B(pending["ck1"]),
        ss2,
        B(pending["t1"]),
        B(local_r["public"]),
        ct2,
    )
    ri = size(open_aead(result["k2"], ciphertext, result["t2"]), 97)
    public_key(ri)

    result["ss2"] = ss2
    result["ri"] = ri
    result["ct2"] = ct2
    return result


def check_handshake_queues(name, state, h):
    # Qri goes from R to I, Qir from I to R.
    check(
        name + ".queue_to_inviter",
        lambda: equal(state["qri"], B(h["queue_to_inviter"])),
    )
    check(
        name + ".queue_to_invitee",
        lambda: equal(state["qir"], B(h["queue_to_invitee"])),
    )
    check(name + ".renew", lambda: equal(state["renew"], B(h["renew"])))


def verify_handshake(h):
    # The inputs are both seeds, secret, time, x and dk of the sides, the random values of the signatures
    # and encapsulations, and the point rI from the third message.
    fields(h, "inviter_seed invitee_seed secret time inviter_prekey invitee_pending "
              "message1 message2 message3 queue_to_inviter queue_to_invitee renew")
    fields(h["invitee_pending"], "ck1 t1 peer prekey")
    fields(h["inviter_prekey"], "public x dk")
    fields(h["invitee_pending"]["prekey"], "public x dk")
    U(h["time"], 4)
    pending = h["invitee_pending"]
    local_i = h["inviter_prekey"]
    local_r = pending["prekey"]
    now = h["time"]

    check(
        "handshake.step1.message1",
        lambda: equal(B(local_i["public"]), B(h["message1"])),
    )
    check(
        "handshake.step1.inviter",
        lambda: verify_prekey(
            "handshake.step1.inviter",
            B(local_i["public"]), 0, now,
            fixed(h["inviter_seed"], 32), local_i,
        ),
        group=True,
    )
    check(
        "handshake.step1.invitee",
        lambda: verify_prekey(
            "handshake.step1.invitee",
            B(h["message1"]), 0, now,
            fixed(h["inviter_seed"], 32),
        ),
        group=True,
    )

    # Clarification: pending.peer is taken to be the inviter's saved FP.
    # The JSON has no separate link for this handshake.
    check(
        "handshake.step1.peer",
        lambda: equal(
            fingerprint(parse_prekey(B(h["message1"]))["idpk"]),
            fixed(pending["peer"], 48),
        ),
    )
    check(
        "handshake.step1.peer_from_seed",
        lambda: equal(
            fingerprint(identity_public(fixed(h["inviter_seed"], 32))),
            fixed(pending["peer"], 48),
        ),
    )

    check(
        "handshake.step2.local_prekey",
        lambda: verify_prekey(
            "handshake.step2.local_prekey",
            B(local_r["public"]), 1, now,
            fixed(h["invitee_seed"], 32), local_r,
        ),
        group=True,
    )

    check(
        "handshake.step2.format",
        lambda: split_message2(B(h["message2"])),
    )
    check(
        "handshake.step2.outer_xr",
        lambda: equal(
            public_bytes(private_key(B(local_r["x"]))),
            split_message2(B(h["message2"]))[1],
        ),
    )
    check(
        "handshake.step2.t1_from_wire",
        lambda: equal(
            handshake_t1(
                B(h["message1"]),
                *split_message2(B(h["message2"]))[:2],
            ),
            B(pending["t1"]),
        ),
    )

    state_r = check(
        "handshake.step2.invitee.derive",
        handshake_r_step2, h,
    )
    state_i = check(
        "handshake.step2.inviter.decrypt",
        handshake_i_step2, h,
    )

    if state_r is not None:
        check(
            "handshake.step2.invitee.message2",
            lambda: equal(state_r["message2"], B(h["message2"])),
        )

    for side, state in (("inviter", state_i), ("invitee", state_r)):
        if state is not None:
            for field in ("t1", "ck1"):
                check(
                    f"handshake.step2.{side}.{field}",
                    lambda field=field, state=state: equal(
                        state[field], B(pending[field])
                    ),
                )

    if state_i is not None:
        check(
            "handshake.step2.received_prekey",
            lambda: verify_prekey(
                "handshake.step2.received_prekey",
                state_i["pr"], 1, now,
                fixed(h["invitee_seed"], 32),
            ),
            group=True,
        )
        check(
            "handshake.step2.prekey_bytes",
            lambda: equal(B(local_r["public"]), state_i["pr"]),
        )
        check(
            "handshake.step2.inner_outer_xr",
            lambda: equal(
                state_i["xr"], parse_prekey(state_i["pr"])["x"],
            ),
        )

    if state_i is not None and state_r is not None:
        for field in ("dh", "ss1", "t1", "ck1", "k1", "xr", "pr"):
            check(
                f"handshake.step2.agreement.{field}",
                equal, state_i[field], state_r[field],
            )

    check(
        "handshake.step3.format",
        lambda: split_message3(B(h["message3"])),
    )

    final_i = None
    if state_i is not None:
        final_i = check(
            "handshake.step3.inviter.derive",
            handshake_i_step3, h, state_i,
        )

    final_r = check(
        "handshake.step3.invitee.decrypt",
        handshake_r_step3, h,
    )

    if final_i is not None:
        check_handshake_queues("handshake.step3.inviter", final_i, h)
        check(
            "handshake.step3.inviter.ri",
            lambda: public_key(open_aead(
                final_i["k2"],
                split_message3(B(h["message3"]))[1],
                final_i["t2"],
            )),
        )

    if final_r is not None:
        check_handshake_queues("handshake.step3.invitee", final_r, h)
        check("handshake.step3.ri_point", public_key, final_r["ri"])

    if final_i is not None and final_r is not None:
        for field in ("ss2", "t2", "sk", "k2", "qri", "qir", "renew"):
            check(
                f"handshake.step3.agreement.{field}",
                equal, final_i[field], final_r[field],
            )

        # For sealing again we use the point
        # that side R authenticated and decrypted.
        check(
            "handshake.step3.inviter.message3",
            lambda: equal(
                final_i["ct2"] + seal(
                    final_i["k2"], final_r["ri"], final_i["t2"]
                ),
                B(h["message3"]),
            ),
        )
        check(
            "handshake.initial_ratchet_roots",
            lambda: equal(
                exp(final_i["sk"], PREFIX + b"ratchet", 64),
                exp(final_r["sk"], PREFIX + b"ratchet", 64),
            ),
        )
        check(
            "handshake.initial_ratchet_ad",
            lambda: equal(H(final_i["t2"]), H(final_r["t2"])),
        )
    return final_r


# ----------------------------------------------------------------------
# Triple Ratchet
# ----------------------------------------------------------------------

MAX_U32 = (1 << 32) - 1
MAX_SKIP = 65536
MAX_SAVED = 1024


def dr_root(root, dh):
    raw = kdf(
        size(root, 32), size(dh, 48), PREFIX + b"dr/rk", 64
    )
    return raw[:32], raw[32:]


def dr_chain(ck):
    size(ck, 32)
    mk = hmac.digest(ck, b"\x01", "sha384")[:32]
    new_ck = hmac.digest(ck, b"\x02", "sha384")[:32]
    return new_ck, mk


def pq_root(root, shared, epoch):
    raw = kdf(
        size(root, 32),
        size(shared, 32),
        PREFIX + b"pq/rk" + U(epoch, 4),
        96,
    )
    return raw[:32], raw[32:64], raw[64:96]


def pq_chain(ck, number):
    raw = exp(
        size(ck, 32),
        PREFIX + b"pq/ck" + U(number, 4),
        64,
    )
    return raw[:32], raw[32:]


def hybrid_key(mk_ec, mk_pq, salt):
    return kdf(
        size(mk_pq, 32),
        size(mk_ec, 32) + size(salt, 24),
        PREFIX + b"hybrid",
        32,
    )


def parse_ratchet_message(raw):
    r = Reader(size(raw, 2728))
    equal(1, r.uint(), "ratchet message kind")
    result = {
        "dh": r.take(97),
        "pn": r.uint(4),
        "n": r.uint(4),
        "epoch": r.uint(4),
        "number": r.uint(4),
        "kind": r.uint(),
        "scka_epoch": r.uint(4),
        "scka_data": r.take(1568),
    }

    public_key(result["dh"])
    require(result["kind"] in (0, 1, 2),
            "SCKA kind 0, 1 or 2", result["kind"])
    if result["kind"] == 0:
        equal(bytes(1568), result["scka_data"], "empty SCKA field")

    result["header"] = raw[:r.pos]
    size(result["header"], 1687)
    result["ciphertext"] = r.take(1041)
    r.end()
    return result


def encode_ratchet_header(m):
    return (
        b"\x01" + size(m["dh"], 97)
        + U(m["pn"], 4) + U(m["n"], 4)
        + U(m["epoch"], 4) + U(m["number"], 4)
        + U(m["kind"]) + U(m["scka_epoch"], 4)
        + size(m["scka_data"], 1568)
    )


def read_chain(chain):
    fields(chain, "key n")
    n = chain["n"]
    U(n, 4)
    return fixed(chain["key"], 32), n


def advance_keys(chain, count, skipped=None, tag=None, pq=False):
    key, n = chain
    require(0 <= count <= MAX_SKIP and n + count <= MAX_U32,
            "a valid chain advance", (n, count))
    for i in range(n, n + count):
        key, mk = pq_chain(key, i) if pq else dr_chain(key)
        if skipped is not None:
            skipped[tag, i] = mk
            if len(skipped) > MAX_SAVED:
                del skipped[next(iter(skipped))]
    return key, n + count


def advance_chain(key, start, target, pq):
    require(0 <= start <= target < MAX_U32,
            "a valid number without counter overflow",
            (start, target))
    key, n = advance_keys((key, start), target - start, pq=pq)
    _, mk = pq_chain(key, n) if pq else dr_chain(key)
    return mk


def ratchet_ec_key(state, message):
    dh = message["dh"]
    n = message["n"]
    skipped = state["skipped"]

    require(len(skipped) <= MAX_SAVED,
            f"at most {MAX_SAVED} skipped EC keys", len(skipped))

    found = [
        entry for entry in skipped
        if entry["n"] == n and fixed(entry["dh"], 97) == dh
    ]
    require(len(found) <= 1, "a unique skipped EC key", len(found))
    if found:
        return fixed(found[0]["key"], 32)

    peer = state["dh_peer"]
    peer = None if peer is None else fixed(peer, 97)

    if peer == dh:
        key, start = read_chain(state["recv"])
    else:
        # On a new DH the length of the previous chain is taken into account first.
        previous = state["recv"]
        previous_n = 0
        if previous is not None:
            _, previous_n = read_chain(previous)

        pn = message["pn"]
        require(previous_n <= pn <= previous_n + MAX_SKIP,
                "a valid length of the previous EC chain",
                (previous_n, pn))

        if peer is None:
            equal(0, pn, "pn of the first DH chain")

        shared = ecdh(fixed(state["dh_self"], 48), dh)
        _, key = dr_root(fixed(state["root"], 32), shared)
        start = 0

    return advance_chain(key, start, n, False)


def parse_scka(state):
    scka = state["scka"]
    if scka == "Wait":
        return "Wait", None

    require(isinstance(scka, dict) and len(scka) == 1,
            "one SCKA state", type(scka).__name__)
    name, data = next(iter(scka.items()))
    require(name in ("SendKey", "SendCt"),
            "Wait, SendKey or SendCt", name)
    fields(data, "ek dk" if name == "SendKey" else "ct")
    return name, data


def ratchet_epochs(state):
    epochs = state["epochs"]
    require(isinstance(epochs, list) and 1 <= len(epochs) <= 32,
            "1 to 32 saved epochs", len(epochs))

    result = {}
    for entry in epochs:
        fields(entry, "epoch recv send skipped")
        e = entry["epoch"]
        U(e, 4)
        require(e not in result, "a unique epoch number", e)
        result[e] = entry

    equal(len(result) - 1, max(result) - min(result), "distance between epochs")

    saved = sum(len(x["skipped"]) for x in result.values())
    require(saved <= MAX_SAVED,
            f"at most {MAX_SAVED} skipped PQ keys", saved)
    return result


def ratchet_pq_key(state, message):
    epochs = ratchet_epochs(state)
    current = max(epochs)
    epoch = message["epoch"]
    number = message["number"]
    kind = message["kind"]
    scka_epoch = message["scka_epoch"]
    mode, params = parse_scka(state)

    alice = state["alice"]
    require(type(alice) is bool, "boolean field alice", alice)

    if kind != 0:
        require(scka_epoch <= current + 1,
                f"SCKA epoch at most {current+1}", scka_epoch)

    if kind == 2 and scka_epoch > current:
        # A new ct is processed before the message key is derived.
        equal(current + 1, scka_epoch, "next SCKA epoch")
        equal(scka_epoch, epoch, "epoch of a message with a new ct")
        equal("SendKey", mode, "state for receiving ct")
        equal(bool(scka_epoch & 1), alice, "initiator of the SCKA epoch")

        dk = fixed(params["dk"], 3168)
        ek = fixed(params["ek"], 1568)
        equal(ek, kem_check_dk(dk), "SCKA key pair")

        shared = kem_decaps(dk, message["scka_data"])
        _, a2b, b2a = pq_root(
            fixed(state["pq_root"], 32), shared, scka_epoch
        )
        key = b2a if alice else a2b
        return advance_chain(key, 0, number, True)

    require(epoch in epochs,
            f"a saved epoch out of {sorted(epochs)}", epoch)
    entry = epochs[epoch]

    found = []
    for item in entry["skipped"]:
        require(isinstance(item, list) and len(item) == 2,
                "a PQ [number, key] pair", type(item).__name__)
        if item[0] == number:
            found.append(item[1])

    require(len(found) <= 1, "a unique skipped PQ key", len(found))
    if found:
        return fixed(found[0], 32)

    key, start = read_chain(entry["recv"])
    return advance_chain(key, start, number, True)


def ratchet_check_authenticated_scka(state, message):
    # The ek check and the transitions are done only after a successful AEAD.
    epochs = ratchet_epochs(state)
    current = max(epochs)
    mode, params = parse_scka(state)
    kind = message["kind"]
    scka_epoch = message["scka_epoch"]

    if kind == 1 and scka_epoch > current:
        equal(current + 1, scka_epoch, "next ek epoch")
        equal(current, message["epoch"], "epoch of a message with a new ek")
        equal("Wait", mode, "state for receiving ek")
        equal(bool(scka_epoch & 1), not state["alice"],
              "sender of the new ek")
        kem_check_ek(message["scka_data"])

    if mode == "SendCt":
        size(B(params["ct"]), 1568)

    if mode == "SendKey":
        ek = fixed(params["ek"], 1568)
        equal(ek, kem_check_dk(B(params["dk"])),
              "saved SCKA key pair")


def ratchet_open(state, message, salt, mk_ec, mk_pq):
    # Clarification: receiver_before.ad already contains H(T2).
    ad = fixed(state["ad"], 48)
    aad = PREFIX + b"msg" + ad + message["header"]
    key = hybrid_key(mk_ec, mk_pq, salt)
    plain = open_aead(key, message["ciphertext"], aad)
    return size(plain, 1025), key, aad


def verify_one_ratchet(index, v):
    prefix = f"ratchet[{index}]"
    fields(v, "receiver_before message content salt")
    state = v["receiver_before"]
    fields(state, "ad alice dh_peer dh_self epochs pq_root prev_n "
                  "recv root scka send skipped")

    message = check(
        prefix + ".header",
        lambda: parse_ratchet_message(B(v["message"])),
    )
    if message is None:
        return

    check(
        prefix + ".header_roundtrip",
        lambda: equal(message["header"], encode_ratchet_header(message)),
    )
    check(
        prefix + ".salt",
        lambda: fixed(v["salt"], 24),
    )
    check(
        prefix + ".content_length",
        lambda: fixed(v["content"], 1025),
    )
    check(prefix + ".epochs", ratchet_epochs, state)
    check(prefix + ".scka_state", parse_scka, state)

    mk_ec = check(prefix + ".ec_key", ratchet_ec_key, state, message)
    mk_pq = check(prefix + ".pq_key", ratchet_pq_key, state, message)

    if mk_ec is None or mk_pq is None:
        return

    opened = check(
        prefix + ".decrypt",
        lambda: ratchet_open(
            state, message, fixed(v["salt"], 24), mk_ec, mk_pq
        ),
    )
    if opened is None:
        return

    plain, key, aad = opened

    # The encryption inputs are salt and 1025 arbitrary bytes of content.
    # Checks of the meaning of the format are done separately in fixed.content.
    check(
        prefix + ".content",
        lambda: equal(B(v["content"]), plain),
    )
    check(
        prefix + ".reencrypt",
        lambda: equal(
            B(v["message"]),
            encode_ratchet_header(message)
            + seal(key, fixed(v["content"], 1025), aad),
        ),
    )
    check(
        prefix + ".authenticated_scka",
        ratchet_check_authenticated_scka, state, message,
    )


def verify_ratchet(v, handshake):
    require(isinstance(v, list) and len(v) > 0,
            "a non-empty list of ratchet vectors", type(v).__name__)
    before = failures
    for index, vector in enumerate(v):
        check(
            f"ratchet[{index}]",
            verify_one_ratchet, index, vector, group=True,
        )
    if handshake is not None and failures == before:
        check("ratchet.history", ratchet_history, v, handshake)


def check_saved_keys(label, state, epochs, skipped_ec, skipped_pq):
    saved = {}
    require(isinstance(state["skipped"], list), "an EC list", label)
    for item in state["skipped"]:
        fields(item, "dh n key")
        U(item["n"], 4)
        saved[B(item["dh"]), item["n"]] = B(item["key"])
    equal(len(state["skipped"]), len(saved), label + "skipped")
    equal(skipped_ec, saved, label + "skipped")
    entries = ratchet_epochs(state)
    equal(sorted(epochs), sorted(entries), label + "epochs")
    saved = {}
    for e, entry in entries.items():
        equal(epochs[e], (read_chain(entry["recv"]), read_chain(entry["send"])),
              label + f"epochs[{e}]")
        require(isinstance(entry["skipped"], list), "a PQ list", e)
        for n, key in entry["skipped"]:
            U(n, 4)
            require((e, n) not in saved, "a unique PQ number", n)
            saved[e, n] = B(key)
    equal(skipped_pq, saved, label + "skipped_pq")


def epoch_chains(alice, a2b, b2a):
    recv, send = (b2a, a2b) if alice else (a2b, b2a)
    return (recv, 0), (send, 0)


def ratchet_history(vectors, handshake):
    # The record inputs are the new dh_self, dk, ct and the number of sendings
    # between snapshots. We also check the chains that decryption does not need.
    keys = {}
    ciphertexts = {}
    sides = {True: [], False: []}
    for i, vector in enumerate(vectors):
        state = vector["receiver_before"]
        message = parse_ratchet_message(B(vector["message"]))
        sides[state["alice"]].append((i, state, message))
        mode, params = parse_scka(state)
        epoch = max(ratchet_epochs(state))
        if mode == "SendKey":
            dk = B(params["dk"])
            equal(keys.setdefault(epoch + 1, dk), dk, "repeated SCKA key")
        elif mode == "SendCt":
            ct = B(params["ct"])
            equal(ciphertexts.setdefault(epoch, ct), ct, "repeated SCKA ct")

    for alice, records in sides.items():
        if records:
            replay_side(alice, records, handshake, keys, ciphertexts)


def replay_side(alice, records, handshake, keys, ciphertexts):
    initial = exp(handshake["sk"], PREFIX + b"ratchet", 64)
    root = initial[:32]
    pq, a2b, b2a = pq_root(initial[32:], bytes(32), 0)
    epochs = {0: epoch_chains(alice, a2b, b2a)}
    mode = "SendKey" if alice else "Wait"
    secret = B(records[0][1]["dh_self"])
    peer = recv = send = None
    if alice:
        peer = handshake["ri"]
        root, ck = dr_root(root, ecdh(secret, peer))
        send = (ck, 0)
    else:
        equal(handshake["ri"], public_bytes(private_key(secret)), "rI")
    prev_n = 0
    skipped_ec, skipped_pq = {}, {}

    for j, (i, state, m) in enumerate(records):
        label = f"ratchet[{i}]."
        current = max(epochs)
        received, sending = epochs[current]
        if send is not None:
            # Both halves advance by the same number of sendings.
            count = read_chain(state["send"])[1] - send[1]
            send = advance_keys(send, count)
            epochs[current] = received, advance_keys(sending, count, pq=True)

        equal(H(handshake["t2"]), B(state["ad"]), label + "ad")
        equal(secret, B(state["dh_self"]), label + "dh_self")
        equal(peer, None if state["dh_peer"] is None else B(state["dh_peer"]),
              label + "dh_peer")
        equal(root, B(state["root"]), label + "root")
        equal(pq, B(state["pq_root"]), label + "pq_root")
        U(state["prev_n"], 4)
        equal(prev_n, state["prev_n"], label + "prev_n")
        equal(mode, parse_scka(state)[0], label + "scka")
        for name, chain in (("recv", recv), ("send", send)):
            actual = state[name]
            equal(chain, None if actual is None else read_chain(actual), label + name)

        check_saved_keys(label, state, epochs, skipped_ec, skipped_pq)

        e = m["scka_epoch"]
        if m["kind"] == 1 and e in keys:
            equal(kem_check_dk(keys[e]), m["scka_data"], label + "ek")
        if m["kind"] == 2 and e in ciphertexts:
            equal(ciphertexts[e], m["scka_data"], label + "ct")
        if j + 1 == len(records):
            continue

        dh = m["dh"]
        if (dh, m["n"]) in skipped_ec:
            del skipped_ec[dh, m["n"]]
        else:
            if dh != peer:
                if recv is not None:
                    advance_keys(recv, m["pn"] - recv[1], skipped_ec, peer)
                prev_n = send[1] if send else 0
                peer = dh
                root, ck = dr_root(root, ecdh(secret, peer))
                recv = (ck, 0)
                secret = B(records[j + 1][1]["dh_self"])
                root, ck = dr_root(root, ecdh(secret, peer))
                send = (ck, 0)
            recv = advance_keys(recv, m["n"] - recv[1], skipped_ec, peer)
            recv = advance_keys(recv, 1)

        if m["kind"] and e == current + 1:
            shared = kem_reconstruct_encaps(
                kem_check_dk(keys[e]), keys[e], ciphertexts[e]
            )
            pq, a2b, b2a = pq_root(pq, shared, e)
            epochs[e] = epoch_chains(alice, a2b, b2a)
            mode = "SendCt" if m["kind"] == 1 else "Wait"
            if len(epochs) > 32:
                del epochs[min(epochs)]
                skipped_pq = {k: v for k, v in skipped_pq.items() if k[0] in epochs}
        elif mode == "SendCt" and m["epoch"] == current:
            mode = "SendKey"

        epoch, n = m["epoch"], m["number"]
        if (epoch, n) in skipped_pq:
            del skipped_pq[epoch, n]
        else:
            chain, sending = epochs[epoch]
            chain = advance_keys(chain, n - chain[1], skipped_pq, epoch, pq=True)
            epochs[epoch] = advance_keys(chain, 1, pq=True), sending


# ----------------------------------------------------------------------
# Entry point
# ----------------------------------------------------------------------

def load_vectors(path):
    def unique(pairs):
        obj = dict(pairs)
        equal(len(pairs), len(obj), "number of unique fields")
        return obj

    def invalid_number(value):
        raise Mismatch(f"expected an integer, got {value}")

    with open(path, "r", encoding="utf-8") as file:
        return json.load(file, object_pairs_hook=unique,
                         parse_float=invalid_number, parse_constant=invalid_number)


def parse_post(raw):
    p = Reader(raw)
    kind, number, previous, time = p.uint(), p.uint(4), p.take(48), p.uint(8)
    name, data = read_name(p), Reader(p.var(2))
    if kind in (1, 3, 16):
        # The working program skips data it does not understand; the vectors have none.
        body = read_body(kind, bytes(16), data)
        data.end()
    else:
        body = data.take(data.left())
    return kind, number, previous, time, name, body, len(raw) - p.left()


def encode_post(post):
    kind, number, previous, time, name, body, _ = post
    return (U(kind) + U(number, 4) + size(previous, 48) + U(time, 8) + encode_name(name)
            + encode_var(encode_body(kind, body), 2))


def post_hash(print_, raw):
    return H(b"msgr/v1/channel" + size(print_, 48) + raw)


def head_hash(print_, raw):
    return H(b"msgr/v1/channel/head" + size(print_, 48) + raw)


def encode_head(version, last, last_hash, pins, tallies):
    """The flag says that the readers may react."""
    raw = U(version, 8) + U(last, 4) + size(last_hash, 48) + U(1) + U(len(pins))
    raw += b"".join(U(number, 4) for number in pins) + U(len(tallies))
    for views, kinds in tallies:
        some = [(place, count) for place, count in enumerate(kinds, 1) if count]
        raw += U(views, 4) + U(len(some)) + b"".join(U(p) + U(count, 4) for p, count in some)
    return raw


def channel_identity(seed):
    return identity_public(exp(size(seed, 32), b"msgr/v1/channel/id", 32))


def verify_channel(v):
    # The inputs are the seed (Z), the time, the name and the data of the records.
    fields(v, "seed fingerprint service read link id posts last_hash head words")
    seed = B(v["seed"])
    print_, at = fingerprint(channel_identity(seed)), service_address(exp(seed, b"msgr/v1/channel/service", 32))
    read = exp(seed, b"msgr/v1/channel/read", 32)
    check("channel.fingerprint", equal, print_, B(v["fingerprint"]))
    check("channel.service", equal, at, B(v["service"]))
    check("channel.read", equal, read, B(v["read"]))
    check("channel.link", equal, encode_link("msgrch:1:", at + print_ + read), v["link"])
    check("channel.id", equal, chunk_id(read, at), B(v["id"]))
    previous = bytes(48)
    for i, raw in enumerate(map(B, v["posts"]), 1):
        post = parse_post(raw)
        check(f"channel.post_{i}", lambda: equal(raw, encode_post(post)))
        check(f"channel.chain_{i}", equal, (i, previous), post[1:3])
        previous = post_hash(print_, raw)
    check("channel.last_hash", equal, previous, B(v["last_hash"]))
    head = v["head"]
    fields(head, "raw version pins tallies")
    check("channel.head", lambda: equal(B(head["raw"]), encode_head(
        head["version"], len(v["posts"]), previous, head["pins"], head["tallies"])))
    words = v["words"]
    fields(words, "said nonce sealed")
    raw = U(len(words["said"])) + b"".join(
        U(number, 4) + fixed(once, 8) + U(int(seen)) + U(was) + U(now)
        for number, once, seen, was, now in words["said"])
    key = exp(read, b"msgr/v1/channel/mark", 32)
    check("channel.words", lambda: equal(
        open_aead(key, size(B(words["sealed"]), 767), b"", fixed(words["nonce"], 12)), pad(raw, 751)))


def verify_channel_pages(v, known):
    # The inputs are the seed, the page nonces and the signatures.
    fields(v, "seed page_0 page_2 page_3")
    public, posts = channel_identity(B(v["seed"])), [B(x) for x in known["posts"]]
    key = exp(B(known["read"]), b"msgr/v1/channel/key", 32)

    def page(index):
        raw = size(B(v[f"page_{index}"]), 16400)
        return size(open_aead(key, raw[12:], U(index, 4), raw[:12]), 16372)

    def signed(raw, body, label=b"channel", of=post_hash):
        signature, rest = raw[:4723], raw[4723:]
        equal(pad(body, len(rest)), rest)
        message = signature_message(label, of(fingerprint(public), body))
        require(verify_ecdsa(public[:97], message, signature[:96]), "a valid ECDSA signature", False)
        require(dsa_verify(public[97:], message, signature[96:]), "a valid ML-DSA signature", False)

    head = page(0)
    check("channel.public", equal, public, head[:2689])
    check("channel.signed_head", signed, head[2689:], B(known["head"]["raw"]), b"channel/head", head_hash)
    check("channel.page", signed, page(2), posts[1])
    check("channel.last_page", signed, page(3), posts[2])


def refuses(parse, value, reason=""):
    try:
        parse(value)
    except (Mismatch, ValueError) as exc:
        require(reason in str(exc), f"a refusal '{reason}'", str(exc))
        return
    raise Mismatch("a wrong sample was accepted")


def verify_rejected(v):
    # Every input is a wrong record. The JSON itself and the hex must be correct.
    # Next to each: a part of the refusal, so that a sample refused for another reason does not pass.
    parsers = {
        "ec_point": (public_key, {
            "hybrid_form": "point format", "off_curve": "not a point of the curve",
            "x_not_reduced": "not a point of the curve", "zero": "not a point of the curve",
        }),
        "mlkem1024_ek": (kem_check_ek, {"coefficient_4095": "coefficient not below q"}),
        "content": (parse_content, {
            "part_outside": "got (2, 2)",
            "no_parts": "got (0, 0)",
            "too_many_parts": "got (0, 17)",
            "part_is_not_in_id": "got (1, 2)",
            "torn_receipt": "1 to 62 ids of 16 bytes",
            "short_photo": "48 bytes at offset 37, got 23",
            "short_queue": "32 bytes at offset 4, got 31",
            "long_queue": "unread remainder",
            "place_nowhere": "place flags 1, 2 or 3, got 0",
            "place_unknown_way": "place flags 1, 2 or 3, got 4",
            "place_empty_ticket": "a ticket not all zeros",
            "place_short_mailbox": "48 bytes at offset 37, got 47",
            "length_outside": "65535 bytes at offset 27",
            "group_text_part_outside": "got (2, 2)",
            "group_short_head": "48 bytes at offset 36, got 44",
            "group_long_leave": "unread remainder",
            "group_empty_name": "name of at most 128 bytes, got 0",
            "group_turned_name": "name without invisible characters",
            "fading_at_once": "lifetime not 0",
            "fading_part_outside": "got (2, 2)",
            "short_timer": "4 bytes at offset 4, got 3",
            "long_timer": "unread remainder",
            "reaction_with_words": "an emoji or empty",
            "reaction_turned": "an emoji or empty",
            "reaction_a_letter": "an emoji or empty",
            "list_part_outside": "got (2, 2)",
            "short_ticks": "4 bytes at offset 16, got 3",
            "pin_not_told": "pinned or taken off, got 2",
            "sticker_with_words": "an emoji, got",
            "sticker_without_emoji": "an emoji, got",
            "sticker_once": "attachment kind, got 135",
            "sticker_of_no_weight": "a sticker of the table",
            "set_of_nothing": "a set of",
            "story_once": "a story is a photo or a video, got 129",
            "story_voice": "a story is a photo or a video, got 2",
            "story_file": "a story is a photo or a video, got 5",
            "short_story": "2 bytes at offset 91, got 1",
            "long_story": "a story is a photo or a video",
            "short_watched": "16 bytes at offset 0, got 15",
            "long_watched": "unread remainder",
            "answer_part_outside": "got (2, 2)",
            "profile_torn": "9 bytes at offset 10, got 2",
            "profile_not_text": "utf-8",
            "profile_name_torn": "3 bytes at offset 11, got 2",
            "profile_name_not_text": "utf-8",
            "profile_voice": "a profile has only a photo",
            "profile_photo_once": "a profile has only a photo",
        }),
        "roster": (parse_roster, {
            "twice": "without repeats", "out_of_order": "without repeats",
            "nobody": "1 to 64 members", "too_many": "1 to 64 members",
            "torn": "48 bytes at offset 90, got 0",
            "torn_record": "4 bytes at offset 92, got 2",
        }),
        "post": (parse_post, {
            "torn": "35 bytes at offset 74, got 34",
            "empty_name": "name of at most 128 bytes, got 0",
            "turned_name": "name without invisible characters",
        }),
        "fragment": (parse_fragment, {
            "number_outside": "number below 1", "nine_parts": "1 to 8 fragments",
            "length_outside": "65535 bytes at offset 14",
        }),
    }
    fields(v, parsers)
    for section, (parse, reasons) in parsers.items():
        fields(v[section], reasons)
        for what, reason in reasons.items():
            check(f"rejected.{section}.{what}", refuses, parse, B(v[section][what]), reason)


def verify_vectors(vectors):
    fields(vectors, "protocol fixed recorded rejected")
    check("protocol", equal, 2, vectors["protocol"])
    f = vectors["fixed"]
    recorded = vectors["recorded"]
    fields(f, "identity safety_code queue envelope fragments letter content about names group "
              "store invite mailbox attachment channel")
    fields(recorded, "handshake errand ratchet channel")
    check("self.ntt_and_encoding", arithmetic_self_check)
    check(
        "self.bip39",
        lambda: equal(
            " ".join(["abandon"] * 23 + ["art"]),
            mnemonic(bytes(32)),
        ),
    )
    queue, mailbox = f["queue"], f["mailbox"]
    for name, verify in (
        ("identity", verify_identity),
        ("safety_code", verify_safety),
        ("queue", verify_queue),
        ("mailbox", verify_mailbox),
        ("channel", verify_channel),
        ("envelope", verify_envelope),
        ("fragments", verify_fragments),
    ):
        check(name, verify, f[name], group=True)

    check("attachment", verify_attachment, f["attachment"], mailbox, group=True)
    letter = check("letter", verify_letter, f["letter"], group=True)
    address = check("content", verify_content, f["content"], queue, mailbox, letter, group=True)
    check("about", verify_about, f["about"], group=True)
    check("names", verify_names, f["names"], group=True)
    check("group", verify_group, f["group"], f["content"], f["identity"], group=True)
    check("invite", verify_invite, f["invite"], f["identity"],
          queue, mailbox, address, group=True)
    check("store", verify_store, f["store"], queue, mailbox, f["channel"]["words"], group=True)
    check("self.network", network_self_check, address, mailbox, f["content"])
    check("rejected", verify_rejected, vectors["rejected"], group=True)
    check("channel.recorded", verify_channel_pages, recorded["channel"], f["channel"], group=True)
    check("errand", verify_errand, recorded["errand"], queue, f["store"], group=True)
    handshake = check("handshake", verify_handshake, recorded["handshake"], group=True)
    check("ratchet", verify_ratchet, recorded["ratchet"], handshake, group=True)


def main():
    path = sys.argv[1] if len(sys.argv) > 1 else Path(__file__).with_name("protocol-v2.json")
    vectors = check("json", load_vectors, path)
    if failures:
        return 1
    check("json", verify_vectors, vectors, group=True)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
