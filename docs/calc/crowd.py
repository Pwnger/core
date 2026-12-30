#!/usr/bin/env python3
"""Errands through people nearby (§11): how many copies are needed and how much airtime they cost.
People stand at points, hear each other no farther than RANGE, and once a step (20 s) each exchanges
with no more than one neighbour, as in Bluetooth. A few have internet and permission. An errand
spreads by a rule, and the reply returns only through those who saw the errand.
Run: python3 docs/calc/crowd.py
"""
import math
import random
import statistics as st
from multiprocessing import Pool

STEP, ASK, REPLY = 20, 3102, 3033


def line(n):
    return {i: {j for j in (i - 1, i + 1) if 0 <= j < n} for i in range(n)}, 0, {n - 1}


def crowd(n, gates, rnd, side):
    while True:
        at = [(rnd.random() * side, rnd.random() * side) for _ in range(n)]
        near = {i: {j for j in range(n) if j != i and math.dist(at[i], at[j]) < 1} for i in range(n)}
        seen, todo = {0}, [0]
        while todo:
            new = near[todo.pop()] - seen
            seen |= new
            todo += new
        if len(seen) == n:
            return near, 0, set(rnd.sample(range(1, n), gates))


def relay(world, rule, rnd, walk=0.0, limit=180):
    """Several different packets for one request, each goes its own relay: the first reply counts."""
    runs = [run(world, rule, rnd, walk, limit) for _ in range(few(len(world[0][world[1]])))]
    ok = [t for t, _, _ in runs if t]
    return min(ok, default=None), sum(s for _, s, _ in runs), sum(k for _, _, k in runs)


def run(world, rule, rnd, walk=0.0, limit=180):
    if rule.get("many"):
        return relay(world, {**rule, "many": False}, rnd, walk, limit)
    near, author, gates = world
    # The errand: who has it, how many hops or copies are left, to how many it has been given already.
    has = {author: rule["start"]}
    gave, knows, reply = {author: 0}, {author}, set()
    sent = 0
    for step in range(1, limit + 1):
        if walk:
            for i in near:
                if rnd.random() < walk:
                    near = {k: set(v) for k, v in near.items()}
                    j = rnd.randrange(len(near))
                    if i != j:
                        for k in near[i]:
                            near[k].discard(i)
                        near[i] = {k for k in near[j] | {j} if k != i}
                        for k in near[i]:
                            near[k].add(i)
        free, order = set(near), list(near)
        rnd.shuffle(order)
        for a in order:
            peers = [p for p in near[a] if p in free]
            if a not in free or not peers:
                continue
            b = rnd.choice(peers)
            free -= {a, b}
            for x, y in ((a, b), (b, a)):
                if x in reply and y in knows and y not in reply:
                    reply.add(y)
                    sent += REPLY
                elif x in has and y not in knows and x not in reply and gave[x] < rule["fan"](len(near[x])):
                    left = rule["split"](has, x)
                    if left is None:
                        continue
                    has[y], gave[y] = left, 0
                    gave[x] += 1
                    knows.add(y)
                    sent += ASK
        # Sending to the network takes seconds: the reply is ready by the next meeting.
        reply |= {g for g in gates if g in has}
        if author in reply:
            return step * STEP, sent, len(knows)
    return None, sent, len(knows)


def hops(start, fan):
    def split(has, x):
        return has[x] - 1 if has[x] > 0 else None
    return {"start": start, "fan": fan, "split": split}


def spray(copies):
    def split(has, x):
        half = has[x] // 2
        if not half:
            return None
        has[x] -= half
        return half
    return {"start": copies, "fan": lambda _: 99, "split": split}


def few(n):
    """How many different people: from 2 to 7, in a crowd a smaller share but more people."""
    return max(2, min(7, math.ceil(math.log2(n + 1))))


RULES = {
    "to everybody": hops(9999, lambda _: 999),
    "8 hops, to 2-7": hops(8, few),
    "to 2": hops(9999, lambda _: 2),
    "to 7": hops(9999, lambda _: 7),
    "to 2-7": hops(9999, few),
    "2-7 different, relayed": {**hops(9999, lambda _: 1), "many": True},
    "sharing 8 copies": spray(8),
    "sharing 128 copies": spray(128),
}


WORLDS = {
    "a chain, 3 between": (lambda r: line(5), 0),
    "a chain, 7 between": (lambda r: line(9), 0),
    "crowd of 100, all close, 1 exit": (lambda r: crowd(100, 1, r, 0.7), 0),
    "crowd of 100, 3 exits": (lambda r: crowd(100, 3, r, 4), 0),
    "crowd of 100, 1 exit": (lambda r: crowd(100, 1, r, 4), 0),
    "crowd of 100, 1 exit, walking": (lambda r: crowd(100, 1, r, 4), 0.03),
    "crowd of 300, 3 exits": (lambda r: crowd(300, 3, r, 7), 0),
}


def table(name):
    world, walk = WORLDS[name]
    out = [f"\n{name}\n{'rule':22} arrived  median  90%   airtime per errand, people"]
    for rule, r in RULES.items():
        rnd = random.Random(1)
        runs = [run(world(rnd), r, rnd, walk) for _ in range(60)]
        ok = sorted(t for t, _, _ in runs if t)
        mid, late = (st.median(ok), ok[int(len(ok) * 0.9)]) if ok else (0, 0)
        sent, held = st.mean(s for _, s, _ in runs), st.mean(k for _, _, k in runs)
        out.append(f"{rule:22} {len(ok) / len(runs):4.0%} {mid:6.0f} s {late:5.0f} s"
                   f" {sent / 1000:7.0f} KB {held:4.0f}")
    return "\n".join(out)


if __name__ == "__main__":
    with Pool() as pool:
        print("\n".join(pool.imap(table, WORLDS)))
