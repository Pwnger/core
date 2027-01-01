#!/usr/bin/env python3
"""How big a file is worth sending: the numbers behind the advised size.

The speed is what one onion connection carried in our own live runs (docs/benchmark), rounded down.
The file goes to every member separately, so a group divides it."""

SPEED = 220  # KB/s through Tor from one phone, all people together
PATIENCE = 5 * 60  # seconds a person is ready to watch the progress
LIMIT = 256  # MiB, the most the protocol takes
CHUNK = 16_384
PIECE = 7 * CHUNK
PAGE = 128 * 1024
# Bytes a second for our own recordings.
CIRCLE = (1_000_000 + 64_000) / 8  # video circle, H.264 and AAC
VIDEO = {"480p": 1_000, "720p": 2_500, "1080p": 5_000}  # kbit/s for a chosen video


def advised(people: int) -> float:
    """MiB that reach everyone in PATIENCE."""
    return min(LIMIT, SPEED * 1000 * PATIENCE / people / 2**20)


if __name__ == "__main__":
    print("people | advised, MiB | the whole limit, hours")
    for people in (1, 2, 5, 10, 31, 63):
        print(f"{people:6} | {advised(people):12.1f} | {LIMIT * 2**20 * people / SPEED / 3.6e6:5.1f}")
    print(f"a circle of 60 s: {CIRCLE * 60 / 1e6:.1f} MB")
    for name, rate in VIDEO.items():
        print(f"{name}: {advised(1) * 2**20 / ((rate + 96) * 125) / 60:.1f} min fit into the advised size")
    room = 12 + 16 + 11 + 16  # nonce, tag, key, the page's own marks
    print(f"a piece takes {PIECE + room} of {PAGE} bytes of a page: {1 - PIECE / PAGE:.1%} lost")
    print(f"chunks in the biggest file: {-(-LIMIT * 2**20 // CHUNK)} (u16 holds 65535)")
    assert PIECE + room <= PAGE and -(-LIMIT * 2**20 // CHUNK) < 65535
