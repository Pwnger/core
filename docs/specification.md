# Protocol specification, version 2

**English** | [Русский](specification.ru.md)

**There has been no external audit; people's safety must not be entrusted to this protocol.**
Places that need an audit are marked "⚠ AUDIT".

The algorithms come from the CNSA 2.0 suite (ML-KEM-1024, ML-DSA-87, AES-256, SHA-384/512); the classical half of the hybrid is P-384 from CNSA 1.0. This is conformity of algorithms, not a certificate. What differs from CNSA 2.0:

- P-384 stands next to the post-quantum algorithms: the suite does not ask for a hybrid.
- Identity keys are derived from the seed through HKDF, otherwise 24 words could not restore them.
- KEM `0x0051` mixes the secrets through SHA3-256: this is how the IETF defines it.
- The password of the database goes through Argon2id: the suite has nothing of the kind.
- Short tags (names of records, checksums, replay tags) are the first bytes of SHA-384 and replace neither secrets nor signatures.

Numbers are big-endian. `|` is byte concatenation. `H` is the whole SHA-384 (48 bytes), `Hn` is the first `n` bytes of SHA-384, `H512` is SHA-512. `HKDF(salt, ikm, info, n)` is HKDF-SHA-512 (RFC 5869). `EXP(k, info, n)` is the same with an empty salt. AEAD is AES-256-GCM (NIST SP 800-38D), nonce 12 bytes, tag 16. `ECDH` is P-384 (SP 800-56A): the point is uncompressed, 97 bytes, the first byte is 4, the result is the x coordinate, 48 bytes; a point off the curve or with a coordinate not less than `p` is an error. An ML-KEM key is checked per FIPS 203, §7.2. `HPKE` is RFC 9180, base mode, KEM MLKEM1024-P384 `0x0051` (draft-ietf-hpke-pq-05), KDF HKDF-SHA384 `0x0002`, AEAD AES-256-GCM `0x0002`. All label strings are ASCII without a terminating zero.

Labels of the identity, the handshake, the ratchet and the envelope begin with `msgr/v1/`, those of the network with `msgr/v2/`.

## 1. Threat model

| Adversary | What it can do | Our answer | What remains |
|---|---|---|---|
| Censor on the network path | Block Tor by address, recognise it by the look of the connection | Built-in Tor bridges and the person's own ones, obfuscated (they need the external program `lyrebird`); without the internet, people nearby (§11) | Where only allow-lists work, Tor does not get through. |
| Tor exit node and the site with the languages (§9.10) | See that somebody takes a language, and by the size which one | Used only when the person downloads a language; circuits of their own, TLS 1.3, every file is checked by its SHA-256. Past Tor only if the person has chosen so: then the site sees their address too | The fact that this program has taken it: the copy of the models is ours |
| Internet provider | Sees that a person uses Tor or a bridge, when and how much | Entry nodes kept for 120 days, their list is in the encrypted database; "only through bridges"; cover cells between letters (§7.1) | The fact itself and the time online. On a phone cover cells are off by default, and then it shows when letters go and roughly how many contacts are online |
| Tor entry node | Knows the IP and the time | Does not know who the other side is; behind it are two layers of vanguard nodes | Time and volume. The vanguard layers are chosen anew at every start instead of being kept for weeks |
| Tor nodes that store service descriptors | See how often one of them is asked for | The address cannot be learned from the descriptor, and the name of the descriptor is new every day | The number of requests to a nameless service |
| Mailbox operator | Sees the numbers of writers, the time, the number of letters; can delete and delay | Does not know IPs, identities or content; every writer has their own number and arrives over separate circuits; a letter is deleted at the sender only after the recipient acknowledges it | When the owner of the mail is online; that writer N and writer M write to the same person; how many people the owner has left letters for and when each collects them; that the owner publishes stories, when, how big they are, how often and when they are taken and, by the time, which of the writers may have watched them. If several people who know each other use the same mailbox, the times of the letters may hint which owner writes to which |
| Contact | Sees when we are online, knows our address | The address changes once a month, when everyone knows of the previous change, and after a contact is removed | For up to 7 days after the removal a former contact still sees us online, and as long as a group or an unanswered invitation into one connects us, as a group member does. If the letter that says we have left their last group with us has not reached them yet, the 7 days begin when it has or when its 14 days are over (§9); a story they were shown they can take until the end of its day. Whoever is shown a story can pass it on |
| Group member | Knows the names and permanent fingerprints of the others, sees when they are online; can show different texts to different people | Every letter is believed only from its own pair of keys; different lists are noticed by their hash | The fingerprint is the same in all groups; one cannot tell whether everybody got the same text. Somebody known only through a group sees us online for up to 180 days after it is no longer needed |
| Channel reader | Knows the link: reads everything and sees when the owner is online; can pass the link on | The channel has its own identity and address; names of contacts do not work there (§13) | The services of the channel and of the owner disappear together: whoever knows both addresses will link them |
| Channel owner | Sees that someone came, when, and how much they took | The reader does not introduce themselves; every channel has its own Tor circuits | If only one person got the link, it is clear who came |
| Group leader | Decides who is in the group; introduces the others and can stand between them | Safety code; people not known or not verified are marked as such | Without comparing the code a substitution is possible. If the leader is gone, the membership can no longer change |
| Observer of the whole network | Compares timing | — | Tor does not protect against this, and we send no dummy letters |
| Quantum adversary | Decrypts recordings, forges classical signatures | ML-KEM-1024 and ML-DSA-87 next to the classical algorithms in the handshake, the ratchet and identity signatures | **Tor itself is classical.** Whoever recorded the connections will later learn who talked to which service, but not the content |
| Someone who intercepts the invite link | Reads the invite and, while it is valid, sees when the inviter is online | Safety code, single use; the link does not contain the main address | A code scanned off the screen in person (§3), or comparing the safety code, rules substitution out. Without them it is possible |
| Whoever seized the device | Reads the disk | Database under a password (Argon2id); Tor state only in memory, except the chosen entry nodes in the same database; service keys are derived from the seed in the database | An unlocked device is not protected: whoever has copied its open database has the seed and with it the keys of all its addresses, the later ones too (§6.2); letters in memory may be written to swap, and hibernation writes the main keys too, if the disk is not encrypted |
| Another program of the same person | Reads the memory of ours, takes a dump | The process is closed to others and leaves no dumps; the main keys lie in locked pages of their own | It can still replace our program on the disk and watch the keyboard and the screen. An administrator is not stopped by this |
| Someone holding the open app | Reads everything on the screen | A password or fingerprint on return, if it is turned on (the phone asks for none by default, the window on a computer locks after 15 minutes without a touch), hidden chats | The keys stay in memory meanwhile; hidden chats that were revealed are visible |
| Someone who forces you to enter the password | Gets the database | A duress password, and a duress PIN for the locked window: erases the key of the database and opens an empty one | Copies made earlier; an empty app raises questions by itself |
| Whoever found a backup file | Sees its size: 40 + 65,552 × N bytes, N is the number of parts (§14) | The file is sealed with a key from the 24 words, any change is noticed (§14) | Whoever has both the file and the words reads everything |

Also visible: to a contact and a mailbox, the size of the handshake (4 envelopes in a row); to a neighbour who carries an errand, the address of the service and a hint that stays the same for this queue and this address (§11); with a mailbox also whose mailbox it is, because the terms of the pass lie openly in the hint (§8).

We do not protect against: an infected OS, someone who sees both ends of a Tor circuit.

**Invariants.** (1) The mailbox contains no functions that decrypt messages. (2) No permanent user identifier leaves for the network in a form open to outsiders. (3) Any parsing or verification error discards the whole object and does not change the state. (4) Tor state and derived service keys are never written to files; the seed they are derived from and the chosen entry nodes (§7.1) are in the password-protected database. (5) With "only through bridges" not a single packet goes to Tor directly, even when no bridges are left in the list.

## 2. Identity

```
seed      = 32 random bytes
words     = BIP-39 English, 24 words (the seed itself is encoded, PBKDF2 from BIP-39 is not used)
d(i)      = HKDF("msgr/v1/seed", seed, "msgr/v1/id/p384" | u8(i), 48)
ec_key    = the first d(i), i = 0, 1, …, for which 0 < d(i) < the order of P-384   (the same selection as in RFC 9180, §7.1.3; after i = 255 — an error)
dsa_seed  = the first 32 bytes of HKDF("msgr/v1/seed", seed, "msgr/v1/id/ml-dsa-87" | 0x00, 48)
IDPK      = p384_pk[97] | mldsa87_pk[2592]                         (2689 bytes)
FP        = H("msgr/v1/identity" | IDPK)                           (fingerprint, 48 bytes)
SIGN(ctx, m) = ECDSA(M) | ML-DSA-87(M), M = "msgr/v1/sig/" | ctx | 0x00 | m   (96 + 4627 = 4723 bytes)
```

`dsa_seed` is `ξ` from FIPS 204 (ML-DSA.KeyGen_internal). ECDSA is P-384 with SHA-384, signature `r[48] | s[48]`; ML-DSA is pure, the context field is empty. Both signatures are randomised: one message gives different signatures, so a signature never serves as a name or as a replay key.

Both signatures must be valid. Exchange keys are not derived from the seed.
Recovery from the seed returns the identity (the same FP). Contacts and history do not come back: contacts are invited again, and the other party sees that the identity is the same.

**Safety code:** `h = H512("msgr/v1/safety" | min(FPa,FPb) | max(FPa,FPb))`, 12 groups: `u40(h[5i..5i+5]) mod 100000`, 5 digits each.

## 3. Invite

`msgr:2:` + unpadded base64url of:

| Field | Bytes |
|---|---|
| version = 2 | 1 |
| s — invite secret | 32 |
| FP of the inviter | 48 |
| created, UTC days since 1970 | 4 |
| place (§6.2), its number is zero | 37, 85 or 117 |
| check: `H4` of everything before | 4 |

Spaces and line breaks inside the link are skipped: mail programs and messengers insert them. The service in an invite is a separate address shared by all unanswered invites; a contact learns the main address only after the handshake.

A handshake can be started within 7 days of the creation date, counted in UTC dates, the last one included. A prekey is accepted for 8 days after it was made: I's when R answers it, R's when I does. Whoever has answered an invite waits for step 3 for 8 days from the date of that answer, and then the contact counts as expired. An invite works once; pasting the same link again returns the contact that was already created. Somebody who has answered our invite but has sent no letter within 60 days of its date counts as expired too. `s` gives the queues `Qi = EXP(s, "msgr/v1/invite/q/i2r", 32)` (from the inviter) and `Qr = EXP(s, "msgr/v1/invite/q/r2i", 32)`.

### 3.1. Verification in person

People cannot confirm each other over the same connection: whoever replaced the link would replace the confirmation too. But a code that the camera reads straight off a screen has no place to be replaced. So the QR code on the screen is longer than the link, while only the link itself is copied and sent:

```
code on the screen = link | "#" | base64url(step[4] | mark[16] | H4(step | mark))
step = UTC time in seconds div 30
mark = EXP(seed, "msgr/v1/screen" | u32(contact) | u32(step), 16)
```

- Whoever scanned it checks that `step` differs from their clock by no more than 4 (2 minutes), marks the inviter as verified and answers with content of type 14 carrying the same step and mark. They read the inviter's FP off the screen itself.
- The inviter computes the mark again. If it matches and no more than 20 steps (10 minutes) have passed, the inviter marks the answering person as verified: only someone looking at the screen saw the mark, and it arrived inside the session with that person's keys.
- An old or unreadable tail is not an error: the contact simply stays unverified. Only the inviter can recognise a foreign mark, and then does not mark the one who answered; the scanner trusts the screen they filmed themselves. From the gallery, the clipboard or a link the tail is not accepted at all, not even a fresh one.

People who already know each other show `msgrsee:1:` | the 60 digits of the safety code. If the scanned code equals one's own, the contact is verified; if not, the mark is removed. This verifies only for the person who scanned.

## 4. Handshake ⚠ AUDIT

Prekey `P` (9083 bytes):

```
version[1]=1 | role[1] (0 inviter, 1 invitee) | unix time, s[4] | IDPK[2689]
| p384_pk[97] | mlkem1024_ek[1568] | SIGN("prekey", everything before)[4723]
```

I is the inviter, R is the invitee. `xI`, `xR`, `rI` in messages are public keys; in `ECDH(a, b)` the first argument is one's own private key. `Encaps` gives the pair `ct, ss`; the recipient finds `ss` through `Decaps`.

1. **I → Qi:** `P_I`. R checks the FP from the link, both signatures, the role and the age (no older than 8 days and no more than a day from the future).
2. **R → Qr:** `ct1[1568] | xR[97] | AEAD(k1, n=0, P_R, aad=T1)`
   ```
   ss1 = ML-KEM-1024.Encaps(ek_I);  dh = ECDH(xR, xI)
   T1  = H512("msgr/v1/hs1" | P_I | ct1 | xR)
   ck1[32] | k1[32] = HKDF(s, dh | ss1, "msgr/v1/hs/1" | T1, 64)
   ```
3. **I → Qi:** `ct2[1568] | AEAD(k2, n=0, rI[97], aad=T2)`, `rI` is the first ratchet key
   ```
   ss2 = ML-KEM-1024.Encaps(ek_R);  T2 = H512("msgr/v1/hs2" | T1 | P_R | ct2)
   SK[32] | k2[32] | Qri[32] | Qir[32] | renew[32] = HKDF(ck1, ss2, "msgr/v1/hs/2" | T2, 160)
   ```
4. **R → Qri:** the first ratchet message, usually its own addresses (type 5). Before it, I does not show the contact as confirmed: an old `P_R` could have been replayed by someone who broke P-384.

I checks in `P_R` the version, role 1, the age, both signatures and that the outer `xR` equals the inner one. I accepts the first valid step 2 and saves its hash, the response and the session in one transaction. A repeat of step 2 and any other step 2 after that are discarded: the response is already in the send queue and repeats by itself. Each side repeats its own step at the intervals of §9 (10 minutes, then doubling up to 12 hours) until it sees the next one or the step has been in the queue for 14 days, and hands it at once to whoever comes for letters. Any valid ratchet message serves I as confirmation: only the owner of `P_R` could read `rI` and respond. R's identity is visible only to the owner of I's keys. Only the prekey is signed, not the transcript, so a signature cannot be used to prove the conversation to a third party. `renew` takes no part in the conversation: it is needed only if one of the sides is restored from a backup (§14).

**Difference from PQXDH:** instead of DH with long-term keys, signed one-time prekeys on both sides and a second encapsulation.

## 5. Ratchet ⚠ AUDIT

Triple Ratchet (Signal, Double Ratchet rev. 4, §3, §5, §6). R starts as Alice (A) with the key `rI`, I as Bob (B). Initial roots: `rk_ec | rk_pq = EXP(SK, "msgr/v1/ratchet", 64)`.

| Function | Definition |
|---|---|
| KDF_RK(rk, dh) | HKDF(rk, dh, "msgr/v1/dr/rk", 64) → rk, ck |
| KDF_CK(ck) | mk = HMAC-SHA384(ck, 0x01), ck' = HMAC-SHA384(ck, 0x02), the first 32 bytes of both |
| KDF_SCKA_RK(rk, ss, e) | HKDF(rk, ss, "msgr/v1/pq/rk" \| u32(e), 96) → rk, ck_A2B, ck_B2A |
| KDF_SCKA_INIT(rk_pq) | KDF_SCKA_RK(rk_pq, 32 zeros, 0) |
| KDF_SCKA_CK(ck, n) | EXP(ck, "msgr/v1/pq/ck" \| u32(n), 64) → ck', mk |
| KDF_HYBRID(mk_ec, mk_pq) | HKDF(mk_pq, mk_ec \| salt, "msgr/v1/hybrid", 32) → AEAD key, n = 0. `salt` is the envelope salt (§6): if the database is rolled back, the number repeats but the key does not. `mk_pq` stands in the salt position on Signal's recommendation; the addition of `salt` is ours |

All message numbers start from zero: message `n` is encrypted with the key before the counter is incremented. This differs from Signal's pseudocode, where the PQ counter starts from 1.

**SCKA with whole keys.** Epoch 0 is derived from `rk_pq`. Odd epochs are started by R, even ones by I. Below, "epoch" is the "PQ epoch" field, that is, whose chain the message is encrypted with; the "SCKA epoch" field only explains the data.

| State | What it sends | When it changes |
|---|---|---|
| Key (starts e+1) | `ek`, PQ epoch = e | `ct` for e+1 arrived: Decaps, epoch e+1 → Waiting |
| Waiting | nothing, PQ epoch = e | `ek` for e+1 arrived: Encaps, epoch e+1 → Ciphertext |
| Ciphertext | `ct`, PQ epoch = e | A message **with PQ epoch = e** arrived → Key (starts e+1) |

The same `ek` and `ct` are repeated. Old `ek` and `ct` (SCKA epoch not greater than the current one) are ignored, ones that are too new are an error. `ct` is processed before the message key is derived; `ek` and the transitions, after the AEAD check. The 32 latest epochs are kept: letters from a mailbox and through people nearby arrive later than direct ones, and every pair of replies starts a new epoch. A message from an older one is discarded and will arrive as a resend (§9). The price is that many old reading keys on the device until new ones push them out.

State changes only after a successful AEAD check. Up to 65 536 numbers can be skipped; the last 1024 skipped keys of each half are remembered. A counter overflow is an error.

Plaintext of an envelope, kind 1:

| Field | Bytes |
|---|---|
| kind = 1 | 1 |
| DH ratchet key (P-384) | 97 |
| pn, n | 4 + 4 |
| PQ epoch, number within the epoch | 4 + 4 |
| SCKA kind: 0 none, 1 ek (1568), 2 ct (1568) | 1 |
| SCKA epoch | 4 |
| SCKA data or zeros | 1568 |
| AEAD(key, content, aad = "msgr/v1/msg" \| H(T2) \| everything above) | 1025 + 16 |

Content (1025 bytes): type[1] | id[16] | time ms[8] | length[2] | data | zeros. The recipient does not check the zero padding, here or elsewhere.

| Type | Data |
|---|---|
| 1 text | part[1] from zero \| parts[1] (up to 16) \| up to 996 bytes of UTF-8; the sender cuts at 974, in a group at 889 (§12): the room for a timer (5) and a reply (17) is always left, so the number of parts does not depend on them. The longest text is 15,584 bytes, in a group 14,224. The first 15 bytes of the id are shared, the last one is the part number |
| 2 received | ids of 16 bytes each, up to 62. Is not itself acknowledged or repeated |
| 3 attachment | kind[1] (1 photo, 2 voice, 3 video, 4 video circle, 5 file, 6 place, 7 sticker, §9.8, 8 set of stickers, §9.9; bit 0x80 — one-time, §10.3, not for kinds 5, 7 and 8 and always with kind 6) \| key[32] \| size[4] \| H of the file[48] \| ms[4] \| width[2] \| height[2] \| name of the file, UTF-8 up to 120 bytes, for kind 5, or of the set, for kind 8 |
| 4 | not used, skipped as an unknown type |
| 5 place | number[4] \| what is present[1] \| … (§6.2) |
| 6 queue | number[4] \| new Q[32]. Rules in §6.3 |
| 7, 8, 9 | groups, §12 |
| 10 disappearing | lifetime in seconds[4], not 0 \| type[1] (1, 3, 13, 16, 19, 21 or 24) \| data of that type. §9.1 |
| 11 chat timer | number[4] \| seconds[4], 0 means off. §9.1 |
| 12 reaction | tag of the letter[16] \| emoji in UTF-8, up to 40 bytes; empty means remove. §9.2 |
| 13 reply | tag of the letter[16] being answered, §9.2 \| type[1] (1, 3, 16, 21 or 24) \| data of that type. §9.3 |
| 14 saw the screen | step[4] \| mark[16]. §3.1 |
| 15 enough | id of the letter[16] with a file: the sender has taken it back or the recipient has refused it. §10.2 |
| 16 place | latitude[4] \| longitude[4] \| accuracy[4] in metres. §9.4 |
| 17 story | as in type 3, only kinds 1, 3 and 4 without the bit 0x80. §15 |
| 18 watched | id of the story[16]. §15.2 |
| 19 reply to a story | id of the story[16] \| type[1] (1; bit 0x80 — a reaction) \| data of type 1. Not in a group. §15.2 |
| 20 profile | number[4] \| since when the photo is there, s[4] \| length[2] \| description, UTF-8 \| length[1] \| name, UTF-8 \| the photo, as in type 3 of kind 1, or nothing. §15.4 |
| 21 list | as type 1, the text is the lines of the list. §9.6 |
| 22 ticks | tag of the letter[16], §9.2 \| points[4], a bit each. §9.6 |
| 23 pin | tag of the letter[16], §9.2 \| 1 pinned, 0 taken off[1]. §9.7 |
| 24 sticker | set[1] \| number[1] \| emoji, UTF-8. §9.8 |

An unknown type is acknowledged and not shown: this way a newer version can write to an older one. So is a letter whose known type (group, disappearing, reply, answer to a story) holds an unknown one.

## 6. Envelope, addresses and queues

### 6.1. Envelope

An envelope is exactly 2768 bytes, from outside indistinguishable from random bytes:

```
salt[24] | AEAD(key = HKDF(salt, Kenv, "msgr/v1/env", 32), n = 0, aad = "", text[2728])
Kenv = EXP(Q, "msgr/v1/envkey", 32)
```

`salt` is taken afresh from the system generator at every sealing: the zero nonce rests on this.

Kind 2 is a handshake fragment: kind[1]=2 | step[1] | assembly[8] = `H8` of the whole message | number[1] | total[1] (up to 8) | length[2] | data, then zeros. All parts except the last are exactly 2714 bytes each. No more than 8 unfinished assemblies are held; a finished one is checked against the hash.

### 6.2. Addresses

Every device has its own version 3 onion service (rend-spec-v3 of the Tor Project). Its key is not stored but derived:

```
service(i) = Ed25519 from the seed EXP(seed, "msgr/v2/onion" | device[16] | u32(i), 32)
```

`device` is 16 random bytes of this database: an identity restored from the words gets other addresses and does not compete with the former device. `i` grows with every new address. A new address hides the device from a former contact, not from somebody who has the seed. An address is the 32 bytes of the public key, the port is 1.

**Place** is where to look for a person: `number[4] | what is present[1] | service[32] | mailbox[32] | ticket[48]`. Bit 0 means there is a service, bit 1 means there is a mailbox and a ticket for it (§8), absent parts are skipped; zero and other bits are an error. So is a ticket of nothing but zeros: in a request it stands for a person's service (§7.2). A contact receives the place as content of type 5 right after the handshake and at every change. The place with the larger number wins. The number is Unix seconds, but at least one more than the previous one: this way it grows even after the database is restored from a copy.

- The main address changes after a contact is removed and every 30 days if all contacts already know the present one; otherwise the change waits for them, but no longer than 180 days. Former addresses live until all contacts acknowledge the new one, but no longer than the same 180 days, and after a removal no longer than 7: through them a former contact sees that we are online. If only somebody known through a group that is no longer needed was erased, the address changes as well, but the former ones keep their usual term: there is no reason to hurry the others. If there are three former ones already, the address does not change then: the oldest would be pushed out. There are never more than three, and after a restore from a backup, until their term ends, five: the next three by number join at most two former ones. With a shorter term two people who open the program at different hours would move twice and never find each other again.
- The address for invites appears with the first link and closes when the last one has expired or whoever answered it has acknowledged our place. After a contact is removed it changes too; the former ones, no more than three, live until their links are answered or expired. Every address answers only those who were told to come there: a person who has only a link gets a refusal at the main address and its former ones, an acquaintance gets one at the address for invites, and stories are not given out there. Otherwise whoever has seen both addresses could find out that they belong to one person.
- "Only through the mailbox": there is no service, the place holds only the mailbox. The exception is a return from a backup: for up to 30 days the program listens on its next addresses (§14), or those who know only the former place would not find it. The former service and the address for invites answer until all contacts acknowledge the new place, but no longer than 30 days: somebody may have given up theirs on the same day and has nowhere else to look for us.
- After a change of the mailbox letters are collected from the former one too, until all contacts acknowledge the new place, but no longer than 30 days. There are no more than two former ones, the first and the last. An unanswered invite may name a former one too, and it is kept until the invite is answered or expires, within the same 30 days. Otherwise two people who changed their mailboxes while apart would write to each other where nobody reads. For the same reason a letter left in one's own mailbox for a contact (§7.3) goes to the one named in the last of our places that the contact knows.

### 6.3. Queues

Each direction has its own secret `Q`. **The name of a queue** on a service or mailbox with the address `at`: `tok = EXP(Q, "msgr/v2/tok" | at, 32)`. Whoever presents `tok` can write and read; it does not reveal the name of the same queue elsewhere.

Once every 7 days the recipient sends a new `Q` as content of type 6 with a number larger than the previous one; a smaller number does not bring an old queue back. The former queue is read for another 15 days. Each side renews its own queue by itself; an unacknowledged request is repeated. This way whoever copied the database loses sight of the queue.

## 7. Connection

### 7.1. Tor

The client is `arti`, there is no separate Tor program. The state and the list of relays live only in the memory of the process (`patches/arti-in-memory.patch`). Only empty directories and lock files get into the temporary directory of the system; they are erased on exit and on locking. The chosen entry nodes are remembered by the encrypted database. Service keys are only in the memory of the process. Vanguards are on in full mode. Every contact, one's own mailbox and every errand of another person get their own stream isolation, that is, their own circuits: otherwise the mailbox operator would link the owner of the mail to those they write to.

**⚠ AUDIT. Entry nodes.** `arti` keeps their list in an open file, and we write nothing of Tor to the disk. A random node at every start would sooner or later lead to a malicious one, so the nodes stand in one and the same row, and the chosen ones are remembered in the password-protected database:

```
E         = EXP(seed, "msgr/v2/entries" | device, 32)
shift     = u64(H8("msgr/v2/entry/shift" | E)) mod 120
term      = (days + shift) div 120
weight(r) = −ln((u64(H8("msgr/v2/entry" | E | u64(term) | RSA fingerprint of the node)) + 1) / 2^64) / speed(r)
```

The nodes with the smallest `weight` are taken: fast ones are chosen more often, and a node that disappears does not change the others. A chosen node is recorded together with the number of the term, up to 60 per term. Recorded nodes that are suitable now come first, in the order of recording; the next one in the row is needed only when there are not enough of them. So a node that vanished from the network list for hours returns to its place. Once in 120 days the row and the list start anew; a clock that went back does not erase the list. Suitable nodes have the flags Guard, Fast, Stable and V2Dir, have no Exit flag and are not in a forbidden country. There are three nodes; if the network list has been received but there is no connection, there are twice as many with every failure, up to 24. If a direct connection has just worked, the first three failures do not count: it is mostly the network itself, not the nodes. On the real lists of August–November 2026 a person meets on average 13 different nodes in 120 days; without the memory in the database it would be 19, and for ordinary Tor with a file on disk at least 9 (`docs/calc/entries.py`). The Guard flag is removed from all other nodes in the directory filter, so `arti` will not turn to a foreign entry node even at start. The exception is the first list itself: it is not on the disk, and at every start without bridges random nodes from those built into `arti` (about two hundred, minus the forbidden countries) hand it over. They see the address and the fact that Tor was started from it, but no circuits with letters go through them. A side effect: in the middle of circuits their weight is slightly different for us than for everyone else.

**User settings**, the same on all platforms: one's own bridges (as lines or a QR code, up to 32), "only through bridges", countries not to enter through. The ways are tried in turn: one's own bridges, the direct way, built-in obfs4 bridges, built-in Snowflake; the one that worked stays until it fails or the network or the settings change. A bridge whose program has closed within the first minute counts as one that did not work. iOS starts no programs: there the same disguises work inside the app. "Only through bridges" removes the direct way. The built-in bridges are the same as in Tor Browser (`crates/net/bridges.txt`). Whoever avoids countries does not get built-in bridges from those countries, nor Snowflake: nobody knows where the relay behind it is. Letters do not leave Tor. Only the files of a language for translation come through an exit node, or past Tor if the person has chosen so (§9.10). Countries come from the address database of `tor-geoip`; it makes mistakes.

The Tor client is built anew if the address from which the computer reaches the network changed, the clock jumped (sleep), not a single cell came from the entry node for 45 seconds (how they are counted without cover cells is below), the connection has not been ready for 5 minutes, or nobody can find the service for 10 minutes. **No network at all** (none of one's own addresses has a way out, three looks 5 seconds apart): the Tor client stops completely and does not send a single packet; letters wait in the queue. Looking for a network once every 5 seconds sends nothing: it only asks the system from which address it would go to 1.1.1.1 or 9.9.9.9 (and to two such over IPv6); two are enough for a way to one of them closed on this computer not to pass for a lost network. When a network appears, the client is built anew without the pauses left by earlier failures. **There is a network, but Tor cannot be entered**: the pauses between tries grow from 10 seconds, doubling up to 600, since every try keeps the radio busy for about a minute. A try ends after 60 seconds without a step forward and without a byte in the last 15; while bytes keep coming it lasts up to 300 seconds without a step: over a slow link the list of relays takes minutes. When the person opens the app or writes, the next try starts at once, and the ways are tried from the same place on. When the network changes, it starts at once too, but from the first way. So a gap shorter than 10 seconds does not break connections, and one longer than 15 always does. While the connection is still being built, the same address back after one missed look is the same network too: what was begun goes on. A bridge inside one's own network with no way out cannot be found like this. If a new connection falls silent before it has worked for an hour, the patience doubles, up to 5 minutes: should Tor relays stop sending padding, clients would otherwise rebuild everything every minute. As soon as the network is no longer ready, all requests of our own in progress and the streams that have come to our service are cut: by themselves they would notice only minutes later. Errands of neighbours and a standalone mailbox wait for their own deadlines. The connections to Tor relays stay: if the network comes back within 5 minutes, the client goes on with them. But as soon as the client is replaced or stopped, they are closed too, and the former client cannot open new ones: otherwise, after "only through bridges", the direct connections would stay in sight for minutes more. A rendezvous with a service is sometimes silent for up to a minute, so after 8 and 16 seconds two more start alongside, and the first successful one is taken.

**Cover cells** (the channel padding of Tor) go between us and the entry node every few seconds in both directions: then the logs of the provider do not show when a letter passes. The longest pause with them in an hour of measurements was 14 seconds, so 45 seconds of silence mean that the connection is dead. On a phone they are off by default: they do not let the radio sleep, and in published measurements an idle phone spent four times as much. A setting turns them on; on computers and through bridges they always go. Without them silence says nothing, and the 45 seconds are counted from a request to which nothing has come. An idle connection is checked by the system itself: after 255 seconds of silence it asks the other end three times, 10 seconds apart, and breaks the connection if there is no answer. While at least one contact is online it does not come to that: polls end earlier (§7.3).

### 7.2. Requests

One request is one stream: a frame, a response, the end. The frame length is known from the first byte. There are two: S = 2988 (6 Tor cells) and L = 16 932 (34 cells); the rest is zeros.

| Operation | Fields after the code[1] | Request | Response |
|---|---|---|---|
| 1 PUT | ticket[48] \| tok[32] \| envelope[2768] | S | S |
| 2 POLL | tok[32] \| ack[8] \| wait, s[2] | S | S |
| 3 CHUNK_PUT | ticket[48] \| id[32] \| number[2] \| how many in the file[2] \| chunk[16400] | L | S |
| 4 CHUNK_GET | id[32] \| number[2] | S | L |
| 5 CHUNK_DROP | id[32] | S | S |
| 6 FETCH | pass[48] \| ack[8] \| wait, s[2] \| start[8] \| count[2] (up to 256) \| closed numbers[8]… | S | S |
| 7, 8 SEALED | hint[48] \| nonce[12] \| AEAD | 3069 (S inside), 17 013 (L inside) | 3016 or 16 960, by the response to the request inside |
| 9 STORY_PUT | ticket[48] \| id[32] \| number[2] \| how many[2] \| start[8] \| chunk[16400] | L | S |
| 10 STORY_GET | terms[16] \| id[32] \| number[2] | S | L |
| 11 STORY_DROP | ticket[48] \| id[32] | S | S |
| 12 MARK | id[32] \| nonce[12] \| AEAD[767], §13 | S | L |

Response: status[1] (0 empty or accepted, 1 record, 2 refusal, 3 start of the mailbox, §8) | data | zeros. Operations 9–11 are carried out only by a mailbox. A person's service needs no ticket, zeros stand there. `ack` is `H8` of the last saved record, or zeros. If there is nothing to give, POLL on a person's service and FETCH on a mailbox hold the stream open for as long as was asked, but no longer than 600 s. A contact has one such wait: a new one closes the previous with the answer "empty". The previous one probably hangs on a dead connection, and a letter given to it would be lost for 20 seconds. For the same reason everything given before a parting is free again after the next meeting. An unknown name is refused only after a look at what is already saved: whoever asks may have got it a moment ago, and a refusal sends them away for long. For the steps of a handshake and for one mailbox owner there are no more than 4, and a new one closes the oldest: several people may have received the same link, and without a limit one could take the places of all.

**SEALED** is a request carried by an outsider (§11). `AEAD(key, nonce, unix time, s[4] | frame S or L, aad = hint)`, the nonce is random. Response: `nonce'[12] | AEAD(EXP(key, "msgr/v2/errand/reply" | nonce, 32), nonce', response, aad = "")`. For a queue `key = EXP(Q, "msgr/v2/errand/key" | at, 32)`, `hint = EXP(Q, "msgr/v2/errand/hint" | at, 32)` padded with zeros to 48; for a mailbox see §8. If the time differs by more than 2 days, the request is refused. Each such request is carried out once: the service remembers `H16("msgr/v2/once" | hint | nonce)` of the last 100 000 and answers a repeat with the same response if it is among the last 256, otherwise it is silent. Without this whoever carries a request could bring it again later, and we would take the contact for online. A request that could not be answered (the network has gone, the disk is full) does not count as carried out. There is no SEALED inside another SEALED.

If a person's service does not know the `tok` or `id`, it refuses, the same way for every reason. A mailbox answers 0: an unknown queue is an empty one to it, a file or a story it does not hold is a missing one, and deleting what is not there succeeds. If a service knows the name but could not save the letter (no room on the disk), it closes the stream without an answer: after a refusal the sender stays away for 10 minutes, after a broken stream it repeats soon. Up to 512 streams at the same time on a person's service and up to 4096 on a mailbox, the first frame must arrive within 20 s.

### 7.3. Who calls whom

A letter is brought by the sender (PUT) or taken by the recipient (POLL), whichever succeeds first. POLL gives the first letter for this contact and holds it for 20 s until the next POLL acknowledges it in `ack`; once it is acknowledged, the next one is taken; if another `ack` arrives, the letters given out are free again. A contact has one ordinary wait, and a new one closes the previous (§7.2): that one is usually left from a dead connection.

- Every contact is polled with one POLL. All waits end together, at moments that are multiples of 240 s by the common clock (UTC), with a random addition of 0–3 s; if such a moment is less than 10 s away, we wait for the next one. The wait is counted once the stream is open: the call itself may be long. So the radio of a phone wakes once for all of them and not for each, and seen from one end the moment says nothing about who is connected with whom: the addition shows only to somebody who watches both. Coming back to somebody absent after a pause of 240 s or longer falls on a common moment too. The poll is held by whoever got through first; the other has no reason to call while there are no more than three letters. If both poll each other, the one with the smaller address continues.
- When a waiting poll ends, for 10 s we assume that the contact will come back for the next letter. After a poll without waiting they will not, and we bring the letter at once. Whoever has just finished a successful poll of their own gives way only to a poll that is open right now: otherwise both would wait for each other.
- Did not get through: a pause of 15 s, then twice as long each time, up to 30 minutes, with random spread. A refusal ("I do not know such a queue") makes it grow the same way, even if the stream opened. If the contact connected to us first or the internet returned, the pause is forgotten. A mailbox that did not answer gets the same growing pause, one for all letters to it. A step of a handshake does not wait for a long pause but goes directly at most 15 s after the last call: it answers somebody who was here a moment ago.
- No more than 6 connections for letters, another 6 for letters to those who are here now (they would otherwise wait behind calls to the absent) and 6 for polls are being built at the same time. Not counted are a poll of somebody who answered less than 10 s ago (the way to them is already there) and a FETCH from one's own mailbox; letters put there count like all others.
- Every address of a contact has three circuits of its own. A call takes the first one, after 8 s the second is started beside it, after 8 s more the third; the one that worked becomes the first. The next call takes the same ones, so it joins a rendezvous that is still going on instead of adding one more: a slow contact would drown in them. If a rendezvous failed or lasts longer than 35 s, a new one takes its place, with a fresh service descriptor: the old one may be left from a network the contact has already gone from. If a request has no answer for 60 s beyond the wait it asked for itself, the circuits older than this request are forgotten. `arti` learns how long building a circuit takes, but no less than 4 s, and so the contact's answer at a rendezvous is awaited for at least 33 s.
- A poll that ended with nothing more than 10 s earlier than it was asked to is repeated only after 15 s: whoever answers at once every time would keep our radio awake.
- If the direct way failed, the letter goes to the recipient's mailbox. If there is none, or it does not answer or refuses, it goes to one's own, but only if the other person is not in touch with us right now: then they look there. Somebody we know who has only a mailbox looks only into theirs, and a letter for them is put with us only when their mailbox is silent or refuses: then they go round people themselves. Such a letter is repeated like an unanswered one, to reach their mailbox too once it is back. If we have changed our own mailbox and they have not acknowledged it yet, the tries alternate: first the one they know, then the present one. Only their acknowledgement may have been lost, and they already look into the new one. As long as they have not acknowledged the present one, a letter that lies in it is repeated soon, like an unanswered one. When neither side has a service and the recipient's mailbox is not known, one's own mailbox is the only way, and the letter is always put there. A letter for somebody of whom neither a service nor a mailbox is known waits while they seem to be coming for it themselves.
- Whoever has only a mailbox does not poll people, except when the mailbox does not answer or when a letter of theirs was refused or lies in their own mailbox: the other person might not have found it there.

## 8. Mailbox

An onion service that holds other people's envelopes and chunks while their owner is away. All mail is in memory: after a restart the mailbox is empty, and the senders repeat (§9). The mailbox stores neither owners nor the rights it gave out: everything is checked with its key `B`.

```
terms     = until which day[4] | megabytes[4] | number[8]
S         = EXP(B, "msgr/v2/pass" | terms, 32)
pass      = terms | S                                                           (48 bytes, held by the owner)
ticket(w) = terms | u64(w) | EXP(S, "msgr/v2/ticket" | u64(w), 24)              (48 bytes, held by a writer)
link      = "msgrbox:1:" + base64url(address[32] | pass[48] | H4(address | pass))
```

The owner makes tickets alone; the number `w` is random and separate for every contact; zero is for one's own outgoing letters. The hint for SEALED is `terms | u64(w) | zeros[24]`, the key is `EXP(ticket, "msgr/v2/errand", 32)`. **⚠ AUDIT.** The terms are the same for the owner and for everybody who writes to them, so a neighbour who carries errands sees that they go to one mailbox, and tells the owner by the zero number. Only a key of the mailbox itself could hide them, and that needs a new kind of request.

- While there is no room in the mailbox, or in what this pass allows, even for one letter, it refuses a FETCH that has nothing to get: the owner learns that no letters can be expected there and polls people directly.
- Every writer has a separate queue, FETCH takes from them in turn; `ack` erases what was acknowledged. A pile of letters from one writer does not hold up the others.
- One writer takes no more than a quarter of the owner's space, the owner's own outgoing letters no more than half. No space means a refusal. Room for a file is taken with its first chunk, for all of them at once: otherwise many files begun together would all stop halfway. Letters are kept for 14 days.
- Outgoing letters (number 0) lie under `tok`; the recipient comes for them with POLL.
- "Closed numbers" in FETCH are the tickets of removed contacts (the last 256). The mailbox throws out everything from them and takes nothing more; the list comes every time, because after a restart the mailbox remembers nothing. A FETCH carried by a neighbour (§11) only adds to the list, up to 1024 numbers in all, because it may have been on its way since before somebody was removed.
- Only a valid FETCH may wait for an answer: a stranger's request does not hold a place.
- At every start the mailbox draws 8 random bytes, its "start". The owner names in FETCH the one they know; if it is neither zeros nor the present one, response 3 with the present bytes comes instead of a letter. This is how the owner learns that the former mail of the mailbox is gone: stories (§15) are put there anew, and the letters that waited there are repeated at once. Somebody without a valid pass is not told the start. The owner remembers the last start after leaving the program too. A STORY_PUT with another start is not taken, the answer names the present one: otherwise chunks put before and after a restart would pass for a whole story.
- Stories lie apart from files, under the name `terms | id`. Only a ticket with the number 0 puts and deletes them, anybody who knows the name takes them. They live for 24 hours and take no more than 3/8 of the owner's space, inside the owner's half.

A single pass cannot be cancelled: one can only wait for its date or change the key of the mailbox together with its address.

## 9. Delivery

A letter lies in the sender's database until the recipient acknowledges it with content of type 2, but no longer than 14 days. States: waiting → in a mailbox or with the recipient → delivered (or "not delivered"). An accepted stream is not a delivery yet: the device might have lost power before saving.

- No acknowledgement for 10 minutes (12 hours if the letter is in a mailbox): content with the same `id` is **encrypted anew**; then the interval doubles up to 12 hours. When the people are in direct touch again, unacknowledged letters are repeated within a minute: the mailbox might have restarted. The same holds if they came while the letter was being put into our own mailbox: they have already looked there. If they come while we are still calling them, we give up the call, and they take the letter themselves.
- The pause of a silent mailbox concerns that mailbox only. If they name another place while a letter is on its way to the former one, the new place is tried at once.
- Acknowledgements are not themselves acknowledged. They are gathered and leave in one letter, and are kept until accepted, but no longer than a week after that letter was made.
- Order: acknowledgements and changes of places and queues alternate with letters, new ones go before repeats. Through people nearby one letter arrives per round trip, and otherwise a stream of acknowledgements would let nothing else through.
- The recipient recognises a repeat by `id`. We carry no more than 12 letters to one contact at a time; what they fetch with a poll comes on top of that.
- While letters may arrive through people nearby (two weeks after such an exchange), the acknowledgement stays for them too.

### 9.1. Disappearing messages

The timer is set for a chat, and every new letter carries it (type 10). A change does not touch letters already sent.

- One's own letter ages from sending, someone else's from being shown on the screen. Those skipped above count as read, but begin to age when they are seen. When the time is up, the letter, its attachment, the reactions to it and what is left in the queue are erased. One's own undelivered letter lives 14 days beyond its time: repeats are made from it (§9).
- If the lifetime of the letter differs from the recipient's timer for the chat, the smaller one applies; 0 means "no timer". Nothing is shorter than 30 seconds: a smaller number is read as 30.
- Between two people either of them changes the timer (type 11). A larger number is newer; if they are equal, the shorter time is in force (0 is the longest). A new number is Unix seconds, but at least one more than the previous one: a database restored from an old copy will not give out one number twice. A number more than 256 ahead of both the known one and the clock is not accepted: otherwise anyone could take the last one.
- To an outdated number, to an equal one with a longer time, and to a letter with a different lifetime, the recipient answers with its own timer: this is how two people agree again when one of them has lost the database.
- In a group the leader sets the timer; it lies in the member list (§12). Channels have no timer.
- A term that cannot be read any more begins anew on that device: the timer of the chat, or a day if it has none.

### 9.2. Reactions

Reactions and replies name a letter by its tag:

```
tag = H("msgr/v1/letter" | FP of the author | id of the letter)[:16]          (the last byte of the id is 0)
```

The sender chooses the `id`, so the `id` alone is not enough: a member of a group could give a letter of their own the `id` of another's, and for those who got it first replies and reactions would belong to the wrong letter.

- A person has one reaction per letter. The later one by the sender's time wins, and the larger `id` if the times are equal. A time up to 2^20 s (12 days) ahead is kept as it is, so that a clock that is ahead does not mix up the order of one person's reactions; one further ahead is read as "now + 5 minutes". A removed reaction stays as an empty record: otherwise a late earlier one would come back.
- An emoji is 1 to 10 characters and at most 40 bytes. The first is from the blocks 2190–23FF, 25A0–27BF, 2900–297F, 2B00–2BFF and 1F000–1FAFF or one of 00A9, 00AE, 203C, 2049, 2122, 2139, 24C2, 3030, 303D, 3297 and 3299, the others are the same or the joiners 200D, FE0F and E0020–E007F. A key is an emoji too: a digit, `#` or `*`, then FE0F and 20E3. Anything else is a parsing error: text cannot be passed in the reaction field.
- A reaction to a letter the recipient does not have waits for it up to 40 days. No more than 64 such letters are waited for from one person in one chat; a reaction to a letter somebody else already waits for is accepted beyond that number as well, but it counts the next time. A letter that was here and has been deleted or has disappeared leaves an empty mark for the same 40 days: reactions to it are dropped and take nobody's places.
- In a group the reaction goes inside type 8 to every member with whom there is a connection already; those met later will not see it. In a channel nobody learns who has reacted: reactions there go another way (§13).

### 9.3. Replies

- A reply carries only the tag of the original letter (§9.2). Everyone takes the quote from their own database, so it cannot be forged, and a letter that disappeared does not live on in it: instead it says that the original is gone.
- A reply to a letter the recipient does not have arrives as an ordinary letter with the same remark. One can reply with text, any attachment or a place, between two people and in a group; channels have no replies.

### 9.4. Places

- Latitude and longitude are signed integers, degrees × 10,000,000 (a step of about 1 cm). A latitude beyond ±90° or a longitude beyond ±180° is a parsing error.
- Accuracy is the radius in metres within which the person is in about two cases out of three: this is how the phone reports it.
- A place travels as an ordinary message: between two people, to a group, to a channel, as a reply and with a disappearing time. It is one point, not tracking.
- A place can also be sent to be seen once. Then it is an attachment of kind 6: a file of the same 12 bytes with a key of its own, which is destroyed on opening (§10.3). By default a place is an ordinary message, the sender decides.
- The client does not show a map itself: to get a piece of it, it would have to give the coordinates to someone else's server. The person opens the map by tapping the pin and chooses which program or site gets them.

### 9.5. Emphasis and links

- A text is UTF-8 with five marks: U+0002 bold, U+001D italic, U+001F underlined, U+001E struck through, U+0016 hidden. A mark switches its style on or off, and the end of the text switches everything off. There is no other emphasis.
- The recipient drops every other control character except the line break and the tab, reads the marks and keeps the text in its only spelling: marks that change nothing disappear, and several at one place stand in the order above. A text with more than 500 changes of style loses all of them and keeps its words; if something in it was hidden, the whole text is.
- Search, quotes, notifications and the check for an emoji see the words without the marks. The size of a letter is counted with them.
- Hidden words are covered until the person touches them. In a quote, a notification, a list of chats and a search result every sign of them except blanks is replaced by U+2592. A link in them opens only after they have been uncovered. This hides words from a glance, not from the recipient.
- `**words**` typed by hand becomes hidden when the letter is sent, and the asterisks go. No letter, digit or asterisk may stand right outside of the pair, and no blank or asterisk right inside of it: this way `2**3**4` and `f(*a, **b)` stay as they are.
- Links are not marked in the letter: the recipient's program finds them in the text it shows, 100 at most. These are addresses with `http://` or `https://`, names that begin with `www.` and names with one of a few known endings; the last two get `https://`. An address with a name before `@`, with a backslash, with a number instead of a name, of a local network or in `.onion` is not a link. An invitation and a link to a channel open inside the program.
- Before a link opens, the person sees the whole address as the browser will get it, with other alphabets in the form `xn--`, and is told that the browser goes past Tor. Nothing is loaded for a preview.

### 9.6. Lists

- A list is a title and 1 to 32 points. It travels like a text, cut into parts: the first line is the title, which may be empty, and every other line is a point. The title and a point are one line of up to 100 characters, cleaned like a description (§15.4). The recipient cleans them anew, drops empty points and everything after the 32nd line, and only then numbers them. A list without points is a parsing error.
- The longest list, 32 points of 100 characters with 4 bytes each, takes 13,232 bytes and fits into one letter to a group.
- Ticks say everything their sender has ticked in this list now: bit 0 is the first point. The later ones win, with the same rules for the time, for a letter that is not here and for a group as in §9.2. A person has a reaction and ticks independently of each other. Bits of points that do not exist are ignored.
- Everybody in the chat can tick and take back only their own ticks. A point is done if anybody has ticked it.
- A list can be a reply, can be answered, can disappear like a text, and goes both to one person and to a group. Channels have no lists: the owner does not know the readers.

### 9.7. Pinned letters

- Anybody in a chat of two or in a group pins a letter for everybody, and anybody takes it off, whoever pinned it. Several letters can be pinned at once.
- Everybody's last word about a letter is kept, with the same rules for the time, for a letter that is not here and for a group as in §9.2, but the state is one for all: whoever said something last is right. For that the time of a new word is at least one more than that of every known one about this letter, and a time ahead of the clock is never cut, as everybody has to keep one and the same number. If the times are equal, the larger `id` decides, then the larger FP. A word more than 2^20 s ahead is dropped: only between clocks that far apart can the state differ.
- When the state changes, a line in the chat says who did it. If the pin has overtaken its letter, the line comes together with the letter. Repeating the same changes nothing and leaves no line; a new word of the same person about the same letter takes the place of their line if that is the last thing in the chat. In a chat with a timer the line disappears by it.
- A pinned letter disappears in its time like any other and leaves the top of the chat with that, and so does one that has been deleted here. In a channel only the owner pins, and it goes another way (§13).

### 9.8. Stickers

**Ours** are pictures inside the program, in six sets. A letter of type 24 names the set and the number, both from zero, and carries an emoji by the rules of a reaction (§9.2): it stands for the sticker in the list of chats and in a program that does not have this one. Any other emoji, or none, is a parsing error. Such a letter goes to a person, to a group and into a channel, may be a reply and may disappear; a story is not answered with it.

**Anybody else's** are attachments of kind 7. A letter of this kind with numbers beyond the table, or with the bit 0x80, is a parsing error.

| Limit | Value |
|---|---|
| Weight | 65 536, 131 072 or 262 144 bytes, the smallest that is enough |
| Side | 64 to 512 px, each |
| Frames | 1 to 100, each 20 to 1000 ms; the only one has 0 ms |
| All frames together | up to 5000 ms and up to 6 553 600 px |

The file is a WebP filled up with zeros to its weight. Its parts, and nothing between them or behind them:

```
"RIFF" | length[4] | "WEBP"
VP8X   = flags 0x12 | zeros[3] | width − 1[3] | height − 1[3]
ANIM   = zeros[6]
ANMF   = x / 2[3] | y / 2[3] | width − 1[3] | height − 1[3] | ms[3] | 0x02 | picture     (one for every frame)
picture = VP8L, or VP8, or ALPH and VP8, exactly of the size of its frame
```

The first frame covers the whole picture, every other one replaces a rectangle inside it. Numbers are little endian, a part of an odd length is followed by a zero.

- The check of all of this, and of the numbers against the letter, decodes no pixel. It is done before sending, when the last piece has come, and every time before the file is opened. Before a sticker is drawn for the first time since the start of the program, all its frames are decoded once, one sticker at a time.
- A file that does not pass is erased, and its letter says that it is damaged. If its hash was right, the letter is acknowledged all the same: what we think of the file is not told to the sender.
- The file is always downloaded, even if the same one lies here already: otherwise the sender would learn what we have.
- A sticker is made from PNG, JPEG, WebP, GIF or APNG, and only the pixels of the source get into it; the colour of a pixel that is not seen is cleared.
- A sticker from a letter can be kept: what is kept is a copy, up to 256 of them, the same file only once. It goes out as any other of kind 7, and the sender does not learn of it.

### 9.9. Sets of stickers

People make sets themselves and give them to one another: as an attachment of kind 8 or as a file in any other way. A set is one flat file of version 1, in which nothing is packed: there are no names of files, no addresses, no scripts and no text but the words of the table. Numbers are big endian.

```
"pwngerStick" | version[1] = 1
count[1] | name | sticker (count times)
sticker = weight[1] | word | n[1] | emoji (n times)
zeros up to 8192 bytes
pictures one after another, each of weight × 65536 bytes
```

`name` and `word` are `length[1] | ASCII`, `emoji` is `length[1] | UTF-8`.

| Limit | Value |
|---|---|
| Stickers in a set | 1 to 30 |
| Name of the set, word of a sticker | 1 to 16 characters: Latin letters, digits and single spaces between them |
| Emoji of a sticker | 1 to 5 different ones, each byte for byte as in `crates/emoji/src/emoji.txt`, without other skins |
| Weight of a picture | 1, 2 or 4 |
| Whole file | 8192 bytes and the pictures, at most 7 872 512 bytes, and nothing after them |

- Every picture is a sticker of the strict form of §9.8, of the smallest weight that is enough for it. No two words of a set are the same, whatever the case of their letters. Whatever breaks any of these rules is not a set: nothing is repaired, skipped or shown in part. The same words, emoji and pictures make only one file.
- **The full name** of a set is its name with `_` for every space, two more `_` and the first 30 hexadecimal digits, in lower case, of the SHA-384 of the file: `Black_cat__3f0c…`. The file is called so, with the extension `.pwngerStick`. The program counts the digits itself and shows all of them. If 30 hexadecimal digits in any case follow the last `__` in the name of a file, they are compared with the counted ones, and a file with other digits is refused as damaged or replaced. Any other name says nothing and is no reason to refuse.
- In a letter of kind 8 the name of the set stands in the field for the name, the number of stickers in `width`, zeros in `height` and `ms`; for `n` stickers the size is 8192 bytes and from `n` to `4n` times 65 536. Anything else, a name against the rules or the bit 0x80 is a parsing error. When the whole file is here, it is read by the rules above and compared with the letter; one that does not pass is erased, and the letter is acknowledged as in §9.8.
- Nothing is drawn or added without a press. Before a set is opened, added or sent, every frame of every sticker of it is decoded once; one from a letter that does not pass is erased, and the letter says so. What is kept is a copy: it stays when the letter disappears. The whole hash is kept with it, and the same file is not added twice. Up to 64 sets are kept, on this device only and in its backups.
- A sticker of such a set goes out as any other of kind 7. The letter does not say from which set it is.

### 9.10. Translation on the device

Nothing of it goes over the network to other people: the letter stays as it came, and what was made of it lies in its record in the database: `{from, to, text or none, original}`. "None" means that it was tried and no other text came of it: the engine gave back the same words, or the program tried by itself and it was too much work. Asking by hand tries again. Of a letter whose language is unknown, missing or our own nothing is written down. `original` means that the person wants to see the letter as it came.

A language takes one way or two, from it into English and from English into it; between two other languages letters go through English. The **general package** is the way from English into the language of the person, together with the detector that tells languages apart; for a person who reads English it is the detector alone. It comes with the first language if it is not there yet. The language of the person is the one their system or the program speaks, if there is a way into it; otherwise the program offers near ones to choose from.

A way is four files at most: the model itself, one or two vocabularies and a short list of words. Their names, sizes and SHA-256 are built into the program (`crates/translate/languages.txt`). They are taken from our copy on `huggingface.co` (`pwn-all/pwnger-translator`, filled by `tools/mirror.py`) over TLS 1.3 with the certificate checked. Hugging Face sends on to a store of its own; the app follows once, and only to `*.hf.co`. Before every language the person chooses the road: through an exit node of Tor, on circuits of their own, or directly, which needs no Tor and shows the site their address. The choice is kept with the language, and asking for it again by the other road goes on from what has come. The size and the SHA-256 are checked before a file is written down as whole and once more whenever it is opened. A file with a wrong sum is thrown away and taken again after a pause; a file that does not come does not hold up the others. The records of the ways have keyed names, like those of reactions: a locked database does not name the languages. But the sizes of the files can be seen in it, and the list of sizes is public, so whoever compares them can tell which languages lie there.

**Which language a letter is in** is told by the detector, a model for 176 languages. What it says weighs 3 times more for the languages that are at hand and 10 times more for the usual language of the chat: the one most of the last 5 text letters of the others are in, those in our own language left out. They are looked for among the last 200 letters of the chat. If all languages of the list together have less than a fifth of the likelihood, nobody can tell. If the files for the language are missing, the program says which are needed and never takes another language instead.

The record of a chat keeps the number of the first letter that is translated by itself: the 20th from the end at the moment when that was switched on. These 20 are translated at once, wherever it was switched on, and go on while the person is in the chat, also after they have left the screen. Letters before it and letters longer than 2048 bytes wait until the person asks; new ones wait until they are on the screen. A letter that falls into more than 800 pieces of words, which are counted before the work begins, is left to the person too: an ordinary one of 2048 bytes has about 540 of them, and one of senseless signs 1900, which would keep the processor of the other person busy for a minute and a half.

## 10. Attachments

The file is padded with zeros to a multiple of 16384. The key `K` is random, new for every file. Chunk `i` of `n`: `AEAD(EXP(K, "msgr/v1/chunk/key" | u16(i), 32), nonce = 0, chunk, aad = u16(i) | u16(n))`, the name is `id = EXP(K, "msgr/v2/chunk/id" | at, 32)` for the service `at` and `EXP(K, "msgr/v2/chunk/id" | at | terms, 32)` for the mailbox `at` (`terms[16]` are from the ticket, §8): with a new pass the file is put there anew, the pieces under the former one belong to another owner. The recipient asks for chunks (CHUNK_GET) first from the sender, then in its own mailbox, then in the sender's mailbox, and says CHUNK_DROP there when the file is assembled. Without a connection of its own, through people nearby (§11), the mailboxes go first until the sender has answered: every question costs minutes there, a mailbox is always in its place, and the sender may be away. When the letter is acknowledged, taken back or out of date, the sender says CHUNK_DROP to the mailboxes too, once; if the program was closed at that moment or the mailbox did not answer, the chunks lie there until their term ends. The sender brings chunks (CHUNK_PUT) to the mailbox the letter went to, or to the recipient if the sender has no connection of their own. If the mailbox has taken no chunk at all, the next try goes to another one in turn: the recipient's mailbox, the one of ours they know of, our present one; that try is a single chunk, the pause is that of the searches below, and smaller files do not wait meanwhile. If a chunk was not found, the next try is after 5 s, then half as often each time down to once a minute, and after a quarter of an hour half as often again, down to once every 6 hours; if the sender does not answer, when it is time to call them again. The limit is 2 MiB for a photo and for voice, 256 MiB for a video and for a file. A message of type 3 is acknowledged when the file is assembled and its hash matches; until then the sender keeps the chunks and carries them through §11.

A photo is decoded with limits, rotated by EXIF, reduced to 2048 and compressed afresh into JPEG: metadata is not carried over. Voice: Opus 16 kbit/s, CBR, mono, 20 ms, up to 5 min; format `u8 length | frame`….

### 10.1. Big files

A file lies in the database in pieces of 7·16384 bytes: a header (size, hash, count of writes, "nobody's", key) and the pieces themselves, sealed under the key of this file. It is never read into memory as a whole: neither when sending, nor when receiving, nor when recording from the camera. The hash is taken outside a transaction and is stored only if the count of writes has not changed meanwhile. A file has one owner: a letter or a draft. A file without an owner is erased the next time the database is opened. When more than 32 MiB has been deleted, the database is compacted as soon as nobody holds it.

A file up to 16 MiB comes by itself, a bigger one when the recipient asks for it, and the recipient can pause it. No more than 256 MiB comes unasked since the chat was last opened, after that small files wait to be asked for too: otherwise anybody could fill the disk. A chunk that has come is not asked for again: after a break, a restart or a change of network the file goes on from the same place. Files over 2 MiB come only straight from the sender: neither mailboxes, nor neighbours, nor other people's internet carry them. With "only through the mailbox" such a file can be sent neither to a person nor to a group, and the program says so at once; a channel hands out its files even then. The time to look for a file is counted from the request, not from the letter. The sender sees the progress by the number of the chunk they are asked for.

The name of a file comes from the other person, so both sides clean it: no control or invisible characters, no `/ \ : * ? " < > |`, no dots at the ends, at most two or four marks over one letter, up to 120 bytes, an extension of up to 60 bytes kept; an empty one becomes `file`. A client may only save such a file where the person says and must never open it by itself.

### 10.2. Cancelling

A letter can be deleted on one's own device. One's own letter that has not arrived stops being sent as well. If a letter with a file may already have left, "enough" (15) follows it. The sender deleted it: the recipient's unfinished file is erased and the letter is marked as cancelled. The recipient deleted an unfinished one: the sender stops keeping chunks for them and sees that the letter has not arrived. "Enough" does not touch a file that is already whole: what has arrived is never erased by someone else's command. "Enough" may overtake the letter about the file: then it is remembered for 40 days, and the download will not start. For a recipient who refused, a repeat of the letter does not count as delivery. "Enough" works only on a file from the person who said it, or for that person.

### 10.3. One viewing

A photo, a voice message, a circle, a video and a place can be sent as one-time: bit 0x80 in the kind of the attachment. Kind 5 ("file") with this bit and kind 6 ("place") without it are parsing errors, in a channel such a record is skipped. Each receiver opens their letter once.

Every file has a random key `F` of its own. An ordinary file keeps it in the header. For anything not sent yet and for a one-time file it lies outside the database, in a keyring beside it: after a deletion the database leaves encrypted pages behind, and nothing in it can be erased at once. An ordinary letter that takes a draft moves `F` into the header.

The keyring is two files, `<database>.keys0` and `<database>.keys1`, written in turn. A file is `noise[131072] | nonce[12] | AEAD(EXP(K | H(noise), "msgr/v1/keyring", 32), number of the write and all F, aad = "keyring")`, `K` is the key of the database. The new file is written with fresh noise and reaches the disk (`fsync`), only then is the previous one overwritten. On opening the whole file with the higher number counts; it is sent to the disk once more, and the previous one is overwritten if there was no time for that. If the disk does not let the keyring be read, the database does not open. If there is no keyring or both files are damaged, nobody has its keys any more: files for one viewing and attachments of drafts are deleted, and the conversations open as usual.

Opening: the file is marked as nobody's, `F` moves from the keyring to memory, and only then is the content shown. Closed — `F` is forgotten and the pieces are deleted. If the program has ended earlier, there is nothing left to open the file with, and the pieces are deleted at the next start. The content cannot be read before opening, nor on the sender's side. The sender's copy lives while at least one receiver waits for it: the last one has confirmed or 14 days have passed — `F` is forgotten.

A backup (§14) takes nothing whose key lies in the keyring: neither one-time files nor the attachment of a draft. A client must delete a voice message as soon as it has been heard, and photos, videos and places on closing, on "back" and when it leaves the screen; it must not save them or show thumbnails, and must forbid screenshots where the system can (Android can, Windows and macOS can be asked, Linux cannot).

## 11. Without the internet

Batch: `"MSGRB1" | count[4] | (kind[1] | data)…`. Kind 1 is an envelope (2768), kind 2 is a letter with an address, `at[32] | SEALED` (3101), which a neighbour with internet will take to the recipient's mailbox or to the recipient, kind 3 is an encrypted attachment chunk (16400) from §10. One's own envelope older than an hour is encrypted afresh before being passed on, then after as long as the letter was old at the previous encryption, but no less than an hour, that is, less and less often: every copy takes a place at everybody around. If a packet of kind 2 has been made from it, no more than a day passes: whoever carries it for others keeps it no longer. A packet of kind 2 is assembled once per envelope: a fresh one at every exchange would multiply copies at neighbours. Acknowledgements and requests to change the queue go first: they free space at the neighbour. A letter that was taken back is given out no more. A file, the local network and Bluetooth carry the same thing.

Exchange over a stream: `"MSGRS1"`, then the initiator sends a one-time HPKE key, the second side sends `HPKE.Seal("")` to it (info `"msgr/v1/sync"`), and from there everything is encrypted with the keys `Export("a2b", 32)` (from the initiator) and `Export("b2a", 32)` (to the initiator), aad empty, nonce is the frame number: 12 bytes, from zero, separately in each direction. Frame: length[4] | AEAD(up to 32 768 bytes); an empty frame ends the list. This does not authenticate the neighbour, but an eavesdropper nearby does not see which records were transferred. Other people's records are kept for 7 days: letters (kinds 1 and 2) up to 16 MiB, attachment chunks up to 48 MiB, separately from each other. When there is no room left, a random record of the same sort goes, not the oldest one: otherwise a stream of garbage would push out everything. One's own unsent letters are never pushed out. Hashes are remembered for 8 days even if the record itself is gone, so it is not brought a second time; when there are more than 30,000 of them, and at the hourly cleaning, 24,000 are left: the oldest of those whose records are gone are forgotten first. The recipient and the author go on carrying a letter like everybody else: otherwise they would name it to neighbours without giving it, and that would show whose it is. The author gives the chunks of an attachment while its letter waits to be sent; after that they are only named. Records of kind 2 live for a day: if the recipient cannot be reached, the carrier tries again after 30 minutes, an hour, two, and then every 4 hours. They do not guarantee delivery. While there is no connection, the packet waits. The recipient recognises their envelope by trial decryption. The mode is off by default: radio and beacons are visible nearby.

**A conversation** goes in rounds, no more than 8 in one connection. The hash of a record is `H16(kind | data)`. In the first round both sides simultaneously send `name[8] | room[4] | zeros[4] | sum[8] × 256`. The room is how many bytes of other people's letters the side will take in the whole conversation, in all its rounds together. Sum number `n` is the XOR of the values `H8(key | hash)` for all known hashes whose first byte is `n`; the key `Export("sum", 32)` is different in every conversation, so records that make different lists look the same cannot be chosen. Then each names only the hashes from the parts where the sums differ: in a crowd the lists are almost the same, and in full they would take all the air. In the following rounds the list begins with the same 16-byte line, followed by the hashes not yet named in this conversation. After the lists come the records that the neighbour lacks, `kind[1] | data…` without a count in front: the kind sets the record length. Letters first, then errands, attachment chunks last. A new round is needed because a response to a handshake exists only after something has been received. With nothing to give and nothing received the sides say goodbye: an empty list both ways, and only then is the connection closed, otherwise Bluetooth would lose what has not been read yet. What was given counts as given once the next list or the goodbye has arrived.

| | Wi-Fi and the local network | Bluetooth |
|---|---|---|
| Hashes in the list | 32,767 | 16,383, the newest ones if not all fit |
| Given per conversation | 4 MiB, of which letters 1 MiB | 512 KiB, about half a minute |
| Other people's letters taken | 1 MiB a minute for all neighbours together, requests for somebody's internet (kind 2) count as other people's even when addressed to us; no less than 64 KiB is named, so that one's own arrive | the same |
| Attachments | up to 2 MiB | up to 1 MiB, larger ones the author gives only over Wi-Fi or the internet. Pieces of other people taken over Wi-Fi go here too. There is no limit per minute as for letters: a stranger's phone nearby can push out with its own pieces the ones we carry for others |
| Pause with the same neighbour | 8 s | 20 s |

**Acknowledgements** wait for 15 to 60 s and are not named in the same conversation; a new letter from the same person puts them off further, but for no more than two minutes. Otherwise a stranger handing a letter to one person after another would see who has something to say right after it: that is the recipient. When the time is over, an acknowledgement hurries like a new letter. Without internet of one's own the same wait applies to errands given to neighbours (kind 2): whoever carries them would see the same. On the usual way no more than eight letters with nothing but acknowledgements wait for one person, and the other acknowledgements go with the next one; of those made for a batch, nearby or in a file, the 100 latest are kept. Answers of a handshake (§4) do not wait: this is how an invite brings together people who are side by side, and a neighbour who has brought step 1 may notice that the answer has appeared here. A file with a batch takes acknowledgements at once.

**Who begins.** The name of a device is random. It changes every 15 minutes and after every Wi-Fi group, otherwise a person could be followed by it. No more than 512 neighbours are remembered. Having heard a neighbour, the side with the smaller name comes at once and then after the usual pause; the side with the larger one after two pauses: the smaller one may not have heard it. Whoever has a letter newer than the last one given, their own or somebody else's, does not wait: the pause between two visits to one neighbour is 1 s over Wi-Fi and 4 s over Bluetooth, with `n` neighbours `n / 2` times longer, but never longer than the usual one; every failure doubles it. Somebody else's letter hurries just like one's own, otherwise the haste would give the author away. Over Wi-Fi the neighbours whose beacon was heard within the last 12 s are visited at once, without waiting for the next beacon, and once more 1.2 s later. Nobody stores routes: for that a letter would have to be marked with its recipient. Failures over Wi-Fi and over Bluetooth are counted separately. A neighbour counts as nearby until five pauses have passed since the last conversation; one device heard in two ways is one neighbour.

**Errands**. When there is no connection of one's own but the nearby exchange is on, any request of §7.2 except those of stories (§15), MARK (§13) and the chunks of files above 2 MiB (§10.1) is sealed (SEALED) and becomes a record that a person with internet will carry out. Kind 4 is `at[32] | SEALED` with a frame S (3101), kind 5 is with a frame L (17 045), kind 6 is a response S, `H16(kind | request)[16] | response` (3032), kind 7 is a response L (16 976). This is how letters, polls, sending and receiving attachments travel. Errands are not put into a file. A poll brought by an outsider does not mean that the contact can be reached directly: it is also given the letter with which we are calling the contact at that very moment. A connection that is only being set up is not missing yet: errands begin once it has failed or there is no network, and go on until it is there again. Otherwise every start would tell the neighbours what is being asked for.
- The author keeps the response keys only in memory and is the only one who can open the response. If it does not open, it is garbage and we keep waiting. No response: a new record with a new nonce, three in all. The first time we wait three times longer than the path there and back usually takes here, then twice as long, but always from 1 to 6 minutes; until the path has been measured, 6 minutes. For a sixth of this time the new record waits for a person who has not seen the previous one. If one's own connection came back, the waiting stops at once.
- Each person gives an errand to 2–7 different people: `ceil(log2(n + 1))`, but no fewer than 2 and no more than 7, where `n` is how many neighbours are visible. This is a target, not a limit: with several exchanges at once there may be more people. The record has neither a copy counter nor a hop count: they would give away the author. It is carried for 20 minutes.
- A response is given only to someone whose hash list contains the errand, and is accepted only if we carried that errand. It returns along this trail (an hour). The author remembers the hashes of received responses so that they are not brought again. A carrier keeps no more than two responses per errand. A response may be garbage, and only the author can check it, so the errand continues to be carried and carried out.
- Other people's errands take up to 16 MiB in memory (the answer to one already taken goes into its place even beyond that), up to 1 MiB and up to 64 new ones from a neighbour per session. If memory is full, only the trail remains: the neighbour will see that the errand has already been offered here.
- Errands (and records of kind 2) are carried out only by someone who has separately allowed it; forbidden by default. Up to 200 MiB per day and up to 6 at a time; the usage is written down before sending, and without that entry the errand does not leave. The answers are counted afterwards, so the errands already begun may go a little over the limit. The program does not announce to anyone that it has internet.
- The carrier and the person with internet see the address of the service and the hint. The hint is the same for this queue and this address, so it shows that two errands come from one author to one recipient, and for a channel, whose readers share the queue, that they concern the same channel. It changes together with the queue or the address. For a mailbox the hint holds the terms of the pass and the number of the writer instead (§8) and stays the same as long as the ticket.

Local network: once every 4 s a datagram `"MSGRL1" | name[8] | TCP port u16` to UDP port 27183, group 239.77.83.71 and the broadcast address of each of its own networks. Its own network is one where the address is private (RFC 1918) or 169.254/16; the beacon does not go to the provider, into a mobile network or a VPN (those give out private addresses too and are told by the name of the interface), and what comes from outside its own networks is dropped. At the same time no more than 4 exchanges that we have begun and 8 that have come, one with each address; each up to 2 minutes. The port changes together with the name: the same port under another name would show that it is one device. A neighbour heard in two networks has several addresses (we remember 4): they are tried in turn, because in one of the networks a beacon may get through and a connection may not.

Bluetooth LE: an advertisement with service data `8d0c41f7-53b2-4e6a-9b1e-f02c77a6d354` = `name[8] | PSM u16`, the exchange over an L2CAP CoC channel with this PSM. The rules are the same. We begin one connection at a time ourselves and answer those who come at once, up to three together. On Linux scanning stops for the duration of the exchange: while it is running, connections do not start. The adapter is switched on only at the moment the person turns the mode on; one that is switched off later stays off. Android goes on scanning but calls nobody during an exchange. There the channel changes together with the name as soon as the exchange in progress is over, and a minute after the app has left the screen the search goes on less often to save the battery. The adapter address is usually permanent and visible nearby: this is the price of the mode. iOS cannot advertise service data: an iPhone puts only the service id on the air, and whoever finds it there connects and reads the same 10 bytes from the characteristic `8d0c41f9-53b2-4e6a-9b1e-f02c77a6d354` of this service. So far only an iPhone asks this way; it calls the others by what they advertise.

**A network of phones** (Android). Without an access point and without Bluetooth, phones gather Wi-Fi Direct groups by themselves and move from one to another, and inside a group the ordinary exchange over the local network runs. There are no routes and no tree. The group name `DIRECT-ms-messages` and the password `messages nearby` are the same for everybody: a name of its own would let a group be followed, and letters are protected by the exchange itself. Channels 1, 6 and 11 (2412, 2437, 2462 MHz); a phone tied to an access point on another channel gathers its group there.

- A phone looks for a group on each channel, in random order, and everywhere; the search everywhere comes last, and with probability 1/4 first. The place the phone has just left comes last in any case.
- Having entered, it stays for 60–120 s, and up to four times longer when it enters the same place again. If nobody talks to it for 40 s, it leaves.
- Having found nothing, it searches again with probability 1/2, otherwise it gathers a group itself. If nobody talks to the owner for 45–90 s (up to four times longer after repeated empty waits), the group is closed even if there are guests in it. After 10–20 minutes the owner gives the place to somebody else.
- The person may choose a role. "Always shares": the phone holds one group until it is switched off, and stays in the network of its access point: letters go through it between the two networks at once. "Only joins": it never gathers a group; having found nobody, it waits for 30–120 s.

## 12. Groups

Up to 64 people. There is no new cryptography: a letter to the group leaves for every member separately, through that member's ratchet (§5). The member list is kept by the creator of the group, the **leader**; nobody else can change it.

| Type (§5) | Data |
|---|---|
| 7 list | part[1] \| parts[1] (up to 16) \| up to 996 bytes of the list. Joined like text |
| 8 letter to the group | group[32] \| epoch[4] \| H of the list[48] \| type[1] (1, 3, 10, 12, 13, 16, 21–23 or 24) \| data of that type. A text part is up to 911 bytes minus the wrappers of a timer (5) and a reply (17), the sender cuts at 889 (§5). All recipients get the same `id` |
| 9 affair | action[1] \| group[32] \| data |

```
group = H384("msgr/v1/group" | FP of the leader | salt)[:24] | salt[8]
list  = group[32] | epoch[4] | title | count[1] | (FP[48] | role[1] | name)…
seat  = Unix seconds, but at least 1 more than the previous one and the epoch of the list[4] | 12 random bytes
name  = length[1] (up to 128) | UTF-8, at least one visible character, without control, invisible or direction-changing characters
```

Members stand in the list in ascending order of FP, without repeats. Role 1 is the leader, 0 a member, others give no rights. After the last member come records "tag[1] \| length[1] \| value": tag 1 is the timer of disappearing messages (seconds[4], §9.1), absent when the timer is off; unknown tags are skipped, a torn record is a parsing error. They are covered by the hash.

| Action | Who to whom | Data |
|---|---|---|
| 1 invitation | the leader to a contact | seat \| title |
| 2 agreement | the invited person to the leader | seat \| name in the group |
| 3 leaving | a member to the leader: refusal or leaving; the leader to a member: removal or dissolution | seat |
| 4 introduction | a member to the leader: whom to introduce; the leader to a member: who wants to meet | FP \| the invite of §3 without the prefix, base64 and the check bytes, from the version through the place; empty means "send me an invite" |

**Membership.** When a person agrees, the leader lets them in: at once while the group has fewer than 16 members, later no more often than once in 10 minutes, everybody who has agreed by then with one list. For this the leader increases the epoch (Unix seconds, but at least one more than before and than the seat numbers of all whom the list lets in) and sends the new list to everyone; it is repeated without a time limit until each member has acknowledged all its parts. The list is not signed: it proves nothing to a third party. It is accepted only from the contact with the leader's FP, only if it is newer than the previous one, only if it contains both the leader and us, and only after we have agreed. A repeated agreement with the same seat does not change the epoch: the leader sends the list once more to that person alone.

- An invitation with a group number that belongs to someone else, with a seat not newer than the known one, or from a person we know only through a group is ignored; there are no more than 8 unanswered ones from one person. An invitation withdrawn before the answer is erased, only its seat stays: an invitation that comes after its own withdrawal is not shown. Up to 8 such seats of one leader are remembered, the oldest is forgotten. To an invitation not newer than the known one, whoever has already answered answers once more, with their own seat: the leader may have come back from an old copy.
- Leaving counts if its seat is not older than the known one, an agreement if the seat is the same or newer: the leader gave the newer one out before coming back from a copy. Newer means with a larger number. A number in a leaving that is 1,048,576 or more ahead of the clock works but is not remembered: nothing larger could be given out after it.
- A letter that comes from an invited person before their agreement is held back by the leader, who invites them once more. So is a letter from somebody who has agreed and waits to be let in: it is shown after the next list. An epoch newer than its own, but less than 2¹⁹ seconds ahead of the present time, the leader takes over and gives out a list newer still, no more than once an hour, as it does when the epoch is the same and the list is another: otherwise a member could make it give out lists without end. One further ahead is noticed by nobody: the other half of the 2²⁰ seconds is left for the lists that follow.
- Whoever writes or agrees when no longer in the group gets the leaving from the leader once more. If the leader came back from a copy where this person is only invited, the invitation goes instead. Whoever has left but still receives lists sends the leaving once more.
- After removal, leaving or dissolution everything not yet sent to that person (or to everyone) is taken off the queue.

**Introductions.** Every pair of members needs shared keys. If two do not know each other, the one with the smaller FP sends an invite of §3 through the leader (with several groups in common, the same one through each of the leaders: one of them may be away for long), and the handshake of §4 goes directly between them. Both sides know in advance whose FP they expect: another one does not fit, and this does not use up the invite. The one with the larger FP, if nothing came, asks for an invite after an hour and then once every 20 hours. A present introduction can be replaced with a new one no more often than once every 20 hours. Until they meet, letters to that person wait at the sender, up to 14 days.

Such a contact is **hidden**: it is not in the contact list and no constant poll (§7.3) is held with it; it is visited once after coming online, and if it has a mailbox, again about every half hour: a letter that did not reach us directly waits there. With more than 32 hidden contacts the half hour grows with their number, so that all together they are visited no more often. If the person writes privately, the contact becomes an ordinary one. When no group needs it any more it is erased, and our address changes, no more often than once a day.

**Letters.**

- The sender is in our list: the letter is shown under the name from the list (people we know ourselves, under the name we gave them). If the epoch of the letter is newer than ours, there is a mark "waiting for the list"; if the epoch is the same but the hash differs, a warning "members have different lists".
- The sender is not in the list but the epoch of the letter is newer (also when we have left: a restored copy may not know that we came back), or there is no list yet after we agreed, or the leader introduces a person who is not in the list, or introduces somebody to us though we have left: the letter is put aside without an acknowledgement, up to 64 per contact and up to 40 days, and is examined again after a new list.
- Otherwise the letter is acknowledged and not shown.
- The sender is blocked (known by FP, so under any number and in any group): everything they write is acknowledged and dropped, an invitation to a group too. If the leader of a group we are in invites us anew, we only leave it. Our stories do not go to them, and a program writes nothing to them in person. Only what the work of the network needs is taken: places, queues, the list of a common group and its affairs. A file that was on its way before still comes and is confirmed when it is whole. They are not told. The device lists them by name to lift the block; of somebody known only from a hidden chat the list says nothing while that chat is out of sight.
- One person may have two contacts (they also met privately, or the person restored from the seed). Letters to the group go to the one whose session was made last, for the inviter by step 2; those not acknowledged by the previous one are queued again as a whole, and so are reactions. A repeat is recognised by the group, the sender's FP and `id`.
- Delivered means that there is nobody left to wait for and at least one has acknowledged. Whoever has not done so within 14 days is counted as not having received it; the number of such people is shown.

## 13. Channels

One person writes, everyone who has the link reads. The log is handed out in the same chunks as attachments (CHUNK_GET, §7.2). What the readers say of it comes in a request of its own (MARK), without a name.

A channel has 32 random bytes `Z` of its own, not linked to the identity of the owner:

```
identity   = §2 from the seed EXP(Z, "msgr/v1/channel/id", 32)
service at = Ed25519 key from EXP(Z, "msgr/v1/channel/service", 32)
R          = EXP(Z, "msgr/v1/channel/read", 32), the reading key
link       = "msgrch:1:" + base64url(at[32] | FP of the channel[48] | R[32] | H4(all of it))
log        = CHUNK_GET(id = EXP(R, "msgr/v2/chunk/id" | at, 32), page number)
page       = nonce[12] | AEAD(EXP(R, "msgr/v1/channel/key", 32), nonce, data | zeros up to 16 372, aad = number[4])
page 0       = public key of the channel[2689] | SIGN[4723] | head
page i ≥ 1   = post i
post       = SIGN[4723] | body
body       = kind[1] | number[4] | hash of the previous post[48] | unix time, ms[8] | title (like a name in §12) | length[2] | data
hash       = H384("msgr/v1/channel" | FP of the channel | body)
SIGN       = signature of the channel identity with the label "channel" over the hash
head       = version[8] | number of the last post[4] | its hash[48] | flags[1] | count[1] | pinned number[4]… | count[1] | (views[4] | count[1] | (emoji[1] | how many[4])…)…
             signed with the label "channel/head" over H384("msgr/v1/channel/head" | FP of the channel | head)
```

| Kind | Data |
|---|---|
| 0 beginning | none. Post 1: the reader learns the title from it |
| 1 text | `0 \| 1 \| UTF-8`: like content of type 1 (§5), in one part, but only the size of the post limits the length |
| 3 file | like content of type 3 (§5); the chunks are taken from the same service (§10) |
| 16 place | as in content of type 16 (§9.4) |
| 24 sticker | as in content of type 24 (§9.8) |

An unknown kind, text not in one part and data that cannot be parsed are not shown, but the hash of the post stays in the chain. Numbers go in a row from 1 to 65,535; the first post has zeros for the previous hash. A post together with its signature is up to 16,372 bytes, anything longer is "limit exceeded". Pages of posts are sealed once, at publication, and are stored in the database as they are. Page 0 is signed and sealed anew after a post, a pin, a change of the flag, and after new views and reactions no more often than once a minute.

- The reader takes page 0. The fingerprint of the key must match the link, and the signature must be valid. Then come the posts the reader does not have, in batches of 6; a new reader starts with the last 50. The hash of the last one must be the one in the head.
- **The head.** The version is the time in Unix ms, but at least 1 more than the previous one. Flag bit 0: the readers may react, other bits are skipped. Up to 32 pinned numbers stand in ascending order without repeats. Sums are given for the latest 50 posts, or for all if there are fewer, the last one stands last; the emoji is a place from 1 to 24 in the list the programs offer, in ascending order, those with nothing are left out. Sums from 1,000 on are rounded down to what a program shows: to 100, from 100,000 to 1,000, from a million to 100,000, from a hundred million to a million. Anything else is a parsing error.
- What the head says besides the log is believed if it came straight from the service, or if its version is newer than the known one: a neighbour (§11) may bring one they have kept. A difference in the pinned numbers becomes a line in the chat, as in §9.7, except for a new reader. A pinned post older than those the reader has is fetched by its number: it is not in the chain of what was read, and only its signature vouches for it.
- A last number above 65,535 is refused. A post is accepted if it opened, the signature is valid, the number is the one asked for, and the previous hash matches the post already read. A batch and the number of the last post go into the database together.
- The hash does not match, or the owner's last post is older than what was read: reading stops with a warning. The owner restored an old copy or shows different things to different people. An old beginning brought by a neighbour (§11) does not count: they could have saved it earlier.
- The reader comes once in 15 minutes, and once a minute while the channel is open on the screen, with a random spread. When the call fails, it is as in §7.3. Every channel has its own stream isolation (§7.1). Without a connection of one's own, errands through people nearby are used, with `R` in place of `Q`.
- **A name works only at the address it was derived for.** At the address of a channel the service answers only for the log and the files of that channel; at the person's other addresses it does not answer for them. Otherwise an acquaintance could ask the channel for their own queue and learn who the owner is. A reader does not admit to knowing files from a channel at any address either.

**What the readers say**. The owner gets sums and nothing that could tell one reader from another.

```
MARK  = id of the log[32] | nonce[12] | AEAD(EXP(R, "msgr/v1/channel/mark", 32), nonce, words | zeros up to 751)
words = count[1] | (number of the post[4] | once[8] | seen[1] | reaction before[1] | reaction now[1])…
```

- A word says "one more has seen this post" (1) or "one reaction less, one more": places in the list of 24, 0 is none. `once` is random and new for every word; a word whose answer was lost is repeated with the same one, and the service counts it once.
- The views of a channel leave together, up to 50. Every reaction leaves alone and says at the same time that its post has been seen. Views whose answer was lost are repeated as they were, without new ones beside them: otherwise two visits of one reader could be tied together. Nothing is said while the last visit to the channel has failed. Each request goes through Tor circuits of its own that nothing else uses, at a random moment within 10 minutes: neither the moment of reading nor the moment of coming online can be read from it. The answer is page 0, as to CHUNK_GET, so both look alike from outside.
- People nearby do not carry MARK, and the service refuses one that came in SEALED: whoever carries it may have the link and would read it.
- The service keeps up to 4,096 words in memory, refuses more (the reader comes again later), and counts them once a minute in one transaction. It counts what is said about the last 50 posts at the moment it is heard. A request with a new word about any other post is refused whole: after the next visit the reader sends the rest again without that word, which stands in no sum and so is not shown as theirs. It remembers `once` of the last 4,096 words, and never goes below zero. What has been heard is also counted when the program closes; if it is killed, the last minute is lost, and a word repeated after a restart or after 4,096 others may be counted twice. While the flag is off the sums of reactions are kept and not given out, and readers keep the last ones they had. A post that leaves the last 50 keeps its last sums.
- A post is seen when its letter has been on the screen. Our own word stands in the sum on our screen at once; while it is not known whether it has arrived, and for a minute after that, sums from a head do not replace it: they may be with it or without it. What was not said while the post was among the last 50 is taken off the sum, and posts whose sums have never come show none.

**What this does not give.** The sums are the word of the owner, who can sign any. Whoever has the link can send words without end, or take reactions off: numbers in a channel are not votes. In a channel with a few readers the owner can guess who has reacted. The log is handed out only by the owner's program: while it is closed there are no new posts, and when its database is lost only a fresh backup continues the channel (§14), the words alone are not enough. A post cannot be taken back from readers and a reader cannot be cut off: only a new channel helps. Whoever knows the link reads and can pass it on. There is no list of readers, but the service sees that someone came, when, and how much they took. The service of the channel and the service of the person run in one program and appear and disappear together: whoever knows both addresses will link them over time. A neighbour who carries errands notices by the constant hint that someone nearby reads one and the same channel, and if the neighbour has the link, which one.

## 14. Backup

One file with the whole database: letters, attachments, contacts, groups, channels, settings.

```
file    = "MSGRBK1\n" | salt[32] | part(0) | part(1) | …
key     = EXP(seed, "msgr/v1/backup" | "MSGRBK1\n" | salt, 32)
part(i) = AEAD(EXP(key, "msgr/v1/backup/part" | u32(i), 32), n = 0, 65536 bytes,
               aad = "MSGRBK1\n" | salt | u32(i) | last[1])
```

Inside the parts lie records `length[4] | key | length[4] | value` one after another; a record with an empty key is the end, followed by zeros. A changed, moved, foreign or missing part is an error, and no database is created.

- **What the backup does not hold.** Disappearing letters, stories, one's own and others' (§15), files for one viewing, recordings and attachments not sent yet (§10.3), the settings of the phone or the window itself, the locks of the database (the password and the duress password), the languages for translation with the way they were downloaded and the language chosen to translate into, Tor entry nodes, other people's records carried through people nearby, sealed envelopes from the queue, the keys of the sessions (§5), of the incoming queues and of a handshake with a known contact: they would open what was caught on its way.
- **How it is written.** Next to its place, under a temporary name, and it takes the place only when it is on the disk as a whole: until then the previous backup is intact. On Android the person chooses the place, and another program keeps it: the finished backup is copied there, and an unfinished copy is deleted on an error. If the phone goes off at that moment, a fragment may stay: it cannot be restored, and that shows at once.
- **Where it can be restored.** Only into a new database and only as a whole, with the same 24 words. The program cannot add a backup or a single letter to a conversation that has already begun.
- **What it does not prove.** The key is derived from the words, and the owner of the words can build any file with software of their own. They could change the database just the same: nobody signs the conversation, and it proves nothing to a third party.

**⚠ AUDIT. A new session.** The ratchet from a backup must not be used for writing: it was used after the backup was made, and keys would repeat. So the restored side (`A`) goes through the handshake of §4 with every known contact once more:

```
s = EXP(renew, "msgr/v1/knock" | FP(A), 32)
```

`A` takes the place of I with this `s`, and the queues are derived from it as well. The other side always listens to the queue `Qi` of the `s` of each of its contacts.

- Steps 1–3 are as in §4, but the identities are already known: a foreign one is an error. Until a valid step 3 the previous session keeps working on the other side; after it the session is replaced and unacknowledged letters are encrypted anew. The contact stays verified: the identities are the same.
- `renew` does not change: the same backup can be restored a second time. If both were restored, the one with the smaller fingerprint begins. But the other may have answered step 1 before it was restored itself and then knows nothing of that answer: a step 1 that comes to the one with the smaller fingerprint shows this, and it begins once more with a new prekey, at least 1 second younger than its last one. If the last one is more than 24 hours ahead of the clock, which has been put right meanwhile, the clock counts: nobody has accepted a prekey from so far ahead.
- Neighbours carry letters for a week (§11), so an old step 1 may come after a newer one. That is why the other side remembers up to four answers it has begun, the oldest by its prekey giving way to a fifth, and completes the one that step 3 fits; after that only the answers to later steps 1 remain, the time being taken from the prekey. A step 1 older than the accepted one is not considered at all. Somebody's step 1 does not cancel its own.
- The parts of a long letter that `A` acknowledged after the backup are lost there. So, having accepted step 3, the other side queues such letters again as a whole, with the same `id`.
- If there is no answer for 6 days, `A` starts with a new prekey: the old one lives for 8. After an accepted step 2, `A` waits 15 days for the first letter: that long step 3 may lie in a mailbox. A second contact with the same person that only a group needs does not start anew while another one works; it waits and is removed: after 60 days if its step 3 has been sent, otherwise as soon as nothing else needs it.
- The numbers of queues and places of the pair start from zero. `A` also listens on its next addresses: it may have moved after the backup, and the numbers of services go in a row. They live until the contacts learn the new place, but no longer than 30 days. If it has moved more often than that or has only a mailbox, `A` also fetches step 2 itself: it polls the queue `Qr` of `s` on the service of the other side. The other side, if it has only a mailbox itself, begins to poll `A` as soon as `A` refuses its letter or the letter goes into its own mailbox, and polls while there is something to give. The mailboxes may have changed after the backup. So the other side, if it has only a mailbox itself, puts its answer to step 1 there (that is where it was found), forgets the former mailbox of `A` at step 3, and repeats the letters already sent under the former keys at once, without waiting for the term of §9.
- A contact comes back by itself if there was a shared key `renew` when the backup was made: whoever gave the invite has it from step 2 on, whoever accepted it from step 3 on. Before that it does not. The original invitation goes on while it is valid; otherwise a new one is needed.
- A group leader who sees a member come back sends an invitation: an old backup may not have the group. Whoever has it just agrees once more. The invitation is repeated without a time limit until it has been acknowledged, and only then does the list follow: one that came earlier would be thrown away.
- A group leader takes the larger of the epoch of the list and the clock and adds 65,537 to overtake what was sent out after the backup. If the same backup is restored once more and the members have a newer epoch after all, the leader learns it from their first letter and takes it over (§12). If there is anybody else in the group or somebody is invited, the list goes out only after the leader has looked through it and confirmed it: whoever was removed after the backup is in it again. Until then the leader writes nothing to the group and does not answer those who are not on the list; repeated invitations to the guests already known do go out. Lists that were waiting to be sent are not in the backup. The owner's channel continues only if nothing was posted in it after the backup: readers who saw those posts will reject others with the same numbers, and those who did not will accept them, so their histories part.

`renew` stays in the database as long as the contact does. Whoever stole the database and the words can use it to pose as the owner of the database, as they could without it; it does not open past letters.

## 15. Stories and the profile

### 15.1. A story

A photo or a video for 24 hours. There is one file for everybody, up to 8 MiB, a video or a circle up to 61 s; the key `K` is random, the chunks are as in §10. A person has no more than 30 living stories; from one contact up to 60 are accepted, because a deletion may arrive later than the story published in its place.

- **For whom.** For all contacts except the chosen ones, or only for the chosen ones; one chooses people and one's own lists. The set is fixed when the story is published. If the choice was changed while the photo or the video was being prepared, only those who were in both get it. A choice about a person applies to all their numbers in the contact list, and it stays if one of these is deleted. Of several contacts with one person the story goes to the one whose session was made last. The lists and the choice itself never leave the device. People known only through a group, not verified and never written to by us, are not among "all".
- **Where it lies.** In the author's mailbox, if there is one: STORY_PUT with the ticket number 0. The name of a chunk is that of a file in a mailbox (§10). After a restart of the mailbox (§8) the author puts the story there anew.
- **When they are told.** Contacts get a letter of type 17 when the whole story lies in the mailbox. If the mailbox does not take it for 2 minutes and the author takes connections, they are told all the same. Without a mailbox, at once. The letter goes the ordinary way, through people nearby too, and lives until the end of the day.
- **How it is taken.** Only when the person has opened it on the screen. First STORY_GET in the author's mailbox, then CHUNK_GET from the author. STORY_GET goes over a Tor circuit of its own, not the one of the letters to this mailbox (§7.1): otherwise the mailbox would know for certain which of the writers is watching. For the same reason an opened story does not bring the poll of this mailbox any nearer, and its answer or silence there does not change the pauses of letters. The author's phone answers only while the story does not lie in the mailbox, or the mailbox is silent or has restarted. Stories do not travel through people nearby. If nothing has come for two minutes, the program says so and looks again when the person asks for it, the author names a new place (§6.2) or is here again, or one's own network returns.
- **The end.** 24 hours after the time of the letter the file and its key are destroyed on both sides. A time in the future is replaced by one's own. The author can delete a story earlier: STORY_DROP to every mailbox where it lay, repeated for up to a day (only the mailbox and the name of the chunk are kept for this, neither the key nor the viewers), and "enough" (15) with its `id` to everybody who may have heard of it. Such an "enough" works only from the author; a letter it has overtaken shows nothing any more.

### 15.2. Watching, replying, reacting

- "Watched" (18) leaves 20–100 s after the story was shown. It is acknowledged and repeated, but for no longer than a day. The time of the viewing is that of the letter, if it is not before the publication and not later than now, otherwise the time it came. It is believed only from somebody the story was sent to, and once.
- A reply and a reaction (19) are letters in the chat of the two. A reaction is one emoji by the rules of §9.2. The letter has only the `id`: everybody takes the picture from their own copy while the story lives, and afterwards the chat says only that the letter was about a story.

### 15.3. Hidden chats

A story goes to hidden contacts as to all others. But until their password is named, the screen says nothing about them: neither their stories, nor their views, nor themselves in the lists and in the number of viewers. If the same person has a contact in sight as well, the screen names that one. If there are no other viewers, publishing answers "nobody would see it".

### 15.4. Profile

- A photo of 512 × 512, JPEG up to 128 KiB, without metadata, a description and a name. Each contact gets a letter and a file with a new key of their own, like any attachment. People known only through a group (§15.1) are not sent the profile.
- The number grows with every change and is not less than the unix time: after a return to a backup it is newer all the same. Only a greater number is accepted; with the same number a later letter replaces a photo that is still on its way. If a backup has no profile, the restored program says so with the number 1, otherwise contacts would keep what was said after the copy. The letter is acknowledged when the photo is assembled.
- The author remembers which number each contact has acknowledged, and repeats the present one until it is acknowledged, without a term. An outdated letter is taken out of the queue.
- The description is one line of up to 64 Unicode characters. Both the author and the recipient clean it: white space becomes a blank, control and invisible characters are thrown out, the rest is brought to NFC, blanks in a row become one, no more than two marks stay over a letter (four in the scripts that need more), the rest is cut off. This is repeated until nothing changes. Characters the program's version of Unicode does not know yet stay as they are, so programs of different years may show a rare line differently. Samples are under `about` in the vectors, those of names under `names`.
- The name is up to 16 characters by the same rules and may be empty. Locks, the shield and ticks (U+1F50F…1F513, 1F6E1, 2611, 2705, 2713, 2714) are thrown out of it together with any U+FE00…FE0F after them: with such signs programs mark a verified contact. It is no address: it is not unique, nobody is looked up or recognised by it. A name the person gave the contact themselves always comes first. If they gave none, the contact keeps for good the first name they called themselves. The chat tells of a new name with a line, and only the person changes the one that is shown: otherwise a contact with the name and the photo of another acquaintance would take that one's place in the list.
- Every recipient checks the photo before it is shown for the first time: an ordinary (baseline) colour JPEG of exactly 512 × 512, with no segments but JFIF without a preview, the tables and the frame itself, and nothing after the end of the file. It is decoded whole in the core, and the system decoders of the phone are never given bytes from somebody else. An unfit photo is thrown away, the former one stays, and the letter is acknowledged: repeating would not mend it.
- The date of the photo is named by the contact, there is nothing to check it with; a date in the future is replaced by one's own time.

## 16. Errors and versions

Errors shown outside: "invalid format", "verification failed", "replay", "limit exceeded", "network". Secrets and the reasons for a cryptographic refusal do not get into the text. A service and a mailbox answer any invalid request with one and the same refusal or close the stream.

The version is the first byte of the invite and the prekey and the prefix of links. The vectors are in `docs/vectors/protocol-v2.json`: `fixed` are computed anew, `rejected` must be rejected by every client, `recorded` is a recorded exchange. They are checked by an independent program, `docs/vectors/verify.py`. There is one algorithm suite per version, there is no negotiation.

## 17. What does not exist yet

Channel mirrors, several devices of one identity, anonymous tokens for mailboxes, post-quantum protection of the Tor network itself, a way through where Tor is closed completely, except people nearby.
