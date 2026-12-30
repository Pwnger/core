#!/usr/bin/env python3
"""A chain of phones without any internet: each is in the network of the one before and shares a network of its own.

    unshare --net --mount python3 tools/chain.py <pwnger-cli built for tests> [people]

The ends know each other, those between know nobody. Root is needed, but nothing outside of the private network and
mount space is touched. The program: `cargo test --no-run` in linux-client, then target/debug/pwnger-cli."""

import pathlib
import queue
import subprocess
import sys
import threading
import time

CLI = pathlib.Path(sys.argv[1]).resolve()
N = int(sys.argv[2]) if sys.argv[2:] else 3
HOME = pathlib.Path("/run/chain")


def sh(line):
    subprocess.run(line, shell=True, check=True)


class Person:
    def __init__(self, i, lab):
        env = {"MSGR_PASSWORD": "bench", "MSGR_LAB": str(lab), "LC_ALL": "C.UTF-8", "PATH": "/usr/bin:/bin"}
        self.program = subprocess.Popen(["ip", "netns", "exec", f"p{i}", CLI, HOME / f"{i}.db"], env=env, cwd=HOME, text=True,
                                        bufsize=1, stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.lines, self.seen = queue.Queue(), []
        threading.Thread(target=self.read, daemon=True).start()
        self.say("")

    def read(self):
        for line in self.program.stdout:
            self.lines.put(line.rstrip())

    def say(self, line, pause=0.0):
        self.program.stdin.write(line + "\n")
        self.program.stdin.flush()
        time.sleep(pause)

    def hear(self, text, seconds=120):
        end = time.monotonic() + seconds
        while True:
            for line in self.seen:
                if text in line:
                    self.seen.remove(line)
                    return line
            try:
                self.seen.append(self.lines.get(timeout=max(0, end - time.monotonic())))
            except queue.Empty:
                raise SystemExit(f"no «{text}», there was: {self.seen[-12:]}") from None


sh("mount -t tmpfs none /run && mkdir -p /run/netns && ip link set lo up")
for i in range(N):
    sh(f"ip netns add p{i} && ip -n p{i} link set lo up")
for i in range(N - 1):  # person i shares, person i + 1 is the guest
    sh(f"ip link add h{i} netns p{i} type veth peer name g{i} netns p{i + 1}")
    sh(f"ip -n p{i} addr add 192.168.{50 + i}.1/24 dev h{i} && ip -n p{i} link set h{i} up")
    sh(f"ip -n p{i + 1} addr add 192.168.{50 + i}.20/24 dev g{i} && ip -n p{i + 1} link set g{i} up")
labs = [HOME / name for name in ("ends", "between")]
for lab in labs:
    lab.mkdir(parents=True)
    (lab / "cut").write_text("")
people = [Person(i, labs[0 < i < N - 1]) for i in range(N)]
try:
    first, last = people[0], people[-1]
    first.say("/invite Zoe")
    last.say(f"/join {first.hear('msgr:').split()[-1]} Anna")
    for person in (first, last):
        person.say("/open 1", 1)
    for n in range(4):  # they get to know each other by files
        for one, other in ((first, last), (last, first)):
            name = f"{n}{one is first}"
            one.say(f"/export {name}", 0.7)
            other.say(f"/import {name}", 0.7)
    for person in people:
        person.say("/near on")
    time.sleep(15)
    took = []
    for n in range(5):
        for one, other, word in ((first, last, f"there{n}"), (last, first, f"back{n}")):
            began = time.monotonic()
            one.say(word)
            other.hear(word)
            took.append(round(time.monotonic() - began, 1))
    print(f"{N} in a row, seconds for each letter: {took}")
finally:
    for person in people:
        person.program.kill()
