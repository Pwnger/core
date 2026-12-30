"""How many different entry nodes a person meets over the period of the lists: our choice with memory in an
encrypted database (§7.1 of the specification), the same without memory, and memory on disk as in ordinary Tor.
    python3 docs/calc/entries.py consensuses-2026-08.tar.xz consensuses-2026-09.tar.xz …
Lists: https://collector.torproject.org/archive/relay-descriptors/consensuses/ (27 MB a month each).
Only standard modules are needed; months are read in parallel, four take about a minute."""
import hashlib
import heapq
import math
import re
import statistics
import sys
import tarfile
from concurrent.futures import ProcessPoolExecutor

PEOPLE, PLACES, TERM, KEPT = 60, 3, 120, 60
NEEDED = {"Guard", "Fast", "Stable", "V2Dir"}


def lists(path):
    """Every sixth hour: {node: speed}, only those fit for entry."""
    out = []
    with tarfile.open(path, "r|xz") as tar:
        for file in tar:
            when = re.search(r"-(\d\d)-(\d\d)-00-00-consensus$", file.name)
            if not when or int(when[2]) % 6:
                continue
            fit, node, flags = {}, None, set()
            for line in tar.extractfile(file).read().decode("latin1").splitlines():
                if line.startswith("r "):
                    node = line.split(" ", 3)[2]
                elif line.startswith("s "):
                    flags = set(line[2:].split())
                elif line.startswith("w ") and NEEDED <= flags and "Exit" not in flags and "Unmeasured" not in line:
                    speed = int(re.search(r"Bandwidth=(\d+)", line)[1])
                    if speed:
                        fit[node] = speed
            out.append(fit)
    return out


def luck(*parts):
    digest = hashlib.blake2b("|".join(map(str, parts)).encode(), digest_size=8).digest()
    return -math.log((int.from_bytes(digest) + 1) / 2**64)


def person_sees(person, all_lists):
    """The different nodes of one person with each way of choosing."""
    lucks, seen, kept, kept_term, tor_row = {}, [set() for _ in range(4)], [], None, None
    for step, fit in enumerate(all_lists):
        day = step / 4

        def best(name, how_many, term):
            known = lucks.setdefault((name, term), {})
            def weight(node):
                if node not in known:
                    known[node] = luck(person, name, term, node)
                return known[node] / fit[node]
            return heapq.nsmallest(how_many, fit, key=weight)

        shift = person * TERM / PEOPLE
        term = (day + shift) // TERM
        row = best("ряд", PLACES + KEPT, term)  # a word here is a seed: another one would give other nodes
        if term != kept_term:
            kept, kept_term = [], term
        # `Entries::choose`: the earlier ones in order that fit now, then the next in the row.
        now = [node for node in kept if node in fit][:PLACES]
        for node in row:
            if len(now) == PLACES:
                break
            if node not in kept:
                kept.append(node)
                now.append(node)
        assert len(kept) <= KEPT, "the program pushes out the extra ones, here it was never needed"
        seen[0].update(now)
        seen[1].update(row[:PLACES])
        for place in range(PLACES):
            seen[2].update(best(place, 1, (day + shift + place * TERM / PLACES) // TERM))
        # Tor chooses once, remembers the order and takes the first ones that are in the list now. Its own
        # rotation every 120 days is not here: with it there would be a few more different nodes.
        tor_row = tor_row or best("диск", 60, 0)
        seen[3].update([node for node in tor_row if node in fit][:PLACES])
    return [len(s) for s in seen]


if __name__ == "__main__":
    with ProcessPoolExecutor() as pool:
        everything = [fit for month in pool.map(lists, sys.argv[1:]) for fit in month]
        people = list(pool.map(person_sees, range(PEOPLE), [everything] * PEOPLE))
    print(f"{len(everything)} lists, which is {len(everything) / 4:.0f} days; {PEOPLE} people")
    names = ("our row, remembered in the database", "our row, not remembered", "a row for every place", "remembered on disk, as in Tor")
    for name, numbers in zip(names, zip(*people)):
        numbers = sorted(numbers)
        print(f"{name:36} different nodes: {statistics.mean(numbers):.1f} on average, no more than {numbers[PEOPLE * 9 // 10 - 1]} for nine of ten")
