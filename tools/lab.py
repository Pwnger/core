#!/usr/bin/env python3
"""Cases from real life over the real Tor network: breaks, blocking, a bad link, strange actions of people.

    python3 tools/lab.py target/release/pwnger-mailbox [--bridges file] [--only word…] [--parallel 4]

Every person has their own network namespace with internet access through NAT; tc and iptables spoil the link. While it
runs, ip_forward, the MSGRLAB chain and one NAT rule are turned on, then everything is removed. Root only, and only on an
empty machine. Bridges are obfs4 or plain lines, one per line of the file.
"""

import argparse
import concurrent.futures
import itertools
import os
import pathlib
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor

from live import CLI, Program, quantiles, write_photo

NUMBERS = itertools.count(2)


def sh(line, check=True):
    done = subprocess.run(line, shell=True, capture_output=True, text=True, check=False)
    if check and done.returncode:
        raise RuntimeError(f"{line}: {done.stderr.strip()}")
    return done.stdout


def fw(*rules):
    for rule in rules:
        sh(f"iptables -w {rule}")


class Place:
    """The network namespace of one person."""

    def __init__(self):
        self.n = n = next(NUMBERS)
        self.ns, self.veth, self.host = f"msgrlab{n}", f"mlab{n}", 2
        sh(f"ip netns add {self.ns}")
        try:
            sh(f"ip link add {self.veth} type veth peer name e0 netns {self.ns} && "
               f"ip addr add 10.77.{n}.1/24 dev {self.veth} && ip link set {self.veth} up && ip -n {self.ns} link set lo up")
            fw(f"-N MLAB{n}", f"-A MSGRLAB -i {self.veth} -j MLAB{n}")
            self.restore()
        except RuntimeError:
            # Nobody else knows of it yet.
            self.close()
            raise

    def restore(self):
        sh(f"ip -n {self.ns} addr replace 10.77.{self.n}.{self.host}/24 dev e0 && ip -n {self.ns} link set e0 up && "
           f"ip -n {self.ns} route replace default via 10.77.{self.n}.1")

    def cut(self):
        sh(f"ip -n {self.ns} link set e0 down")

    def move(self):
        """Another network: a new address, the earlier connections are dead."""
        sh(f"ip -n {self.ns} addr flush dev e0")
        self.host += 1
        self.restore()

    def link(self, spec):
        """Loss, delay, speed, in both directions."""
        for dev in (f"ip netns exec {self.ns} tc qdisc replace dev e0 root", f"tc qdisc replace dev {self.veth} root"):
            sh(f"{dev} {spec}")

    def only(self, addresses):
        """Let through only to these addresses, silently drop the rest."""
        fw(*(f"-A MLAB{self.n} -d {a} -j RETURN" for a in addresses), f"-A MLAB{self.n} -j DROP")

    def close(self):
        # The namespace does not disappear at once, and the next run needs the link name.
        sh(f"ip link del {self.veth}; ip netns del {self.ns}", check=False)
        for rule in (f"-D MSGRLAB -i {self.veth} -j MLAB{self.n}", f"-F MLAB{self.n}", f"-X MLAB{self.n}"):
            sh(f"iptables -w {rule}", check=False)


def lan(*places):
    """A shared local network; it has no internet."""
    n = next(NUMBERS)
    sh(f"ip link add mlabbr{n} type bridge && ip link set mlabbr{n} up")
    for k, p in enumerate(places, 1):
        sh(f"ip link add mlab{n}w{k} type veth peer name w{n} netns {p.ns} && ip link set mlab{n}w{k} master mlabbr{n} up && "
           f"ip -n {p.ns} addr add 10.78.{n}.{k}/24 dev w{n} && ip -n {p.ns} link set w{n} up && "
           f"ip -n {p.ns} route replace 239.0.0.0/8 dev w{n}")


class Person:
    def __init__(self, case, name):
        self.case, self.name, self.place, self.run = case, name, Place(), None
        case.people.append(self)
        self.file = case.home / f"{name}.db"
        self.start()

    def start(self, online=True):
        new = not self.file.exists()
        self.run = Program(f"{self.case.n}-{self.name}-{next(NUMBERS)}", str(CLI), str(self.file), cwd=self.case.home,
                           props=[f"NetworkNamespacePath=/run/netns/{self.place.ns}"])
        if new:
            self.run.say("")
        if online:
            self.run.hear("online through Tor", 240)

    def signal(self, name):
        sh(f"systemctl kill -s {name} {self.run.unit}")

    def kill(self):
        self.signal("SIGKILL")
        self.run.out.wait()

    def quit(self):
        self.run.say("/quit")
        self.run.out.wait()

    def say(self, *lines):
        for line in lines:
            self.run.say(line)

    def hear(self, text, seconds=300):
        return self.run.hear(text, seconds)[0]

    def history(self, sender):
        """What is in the database: the program is started without a network and the whole conversation is read in order."""
        self.quit()
        self.place.cut()
        self.start(online=False)
        # The console prints the conversation when something changes in it.
        self.say("/open 1", "history.")
        time.sleep(5)
        self.say("/help")
        self.run.hear("/open", 20)
        return [line.removeprefix(f"{sender}: ") for _, line in self.run.seen if line.startswith(f"{sender}: ")]


class Case:
    def __init__(self, args):
        self.n, self.args = next(NUMBERS), args
        self.home = pathlib.Path(tempfile.mkdtemp(prefix="msgrlab-", dir="/var/tmp"))
        self.people, self.programs, self.notes = [], [], []

    def pair(self):
        a, b = Person(self, "a"), Person(self, "b")
        self.meet(a, b)
        return a, b

    def meet(self, a, b, seconds=300, name="Boris"):
        began = time.monotonic()
        a.say(f"/invite {name}")
        link = a.run.hear("msgr:2:")[1]
        b.say(f"/join {link} Anna")
        done = max(a.hear(f"connected: {name}", seconds), b.hear("connected: Anna", seconds))
        self.note("introduction", done - began)

    def note(self, what, seconds):
        self.notes.append(f"{what} {seconds:.1f} s")

    def talk(self, a, b, tag, count=6, seconds=300):
        """One message in each direction in turn."""
        took = []
        for i in range(count):
            x, y, who = (a, b, "Anna") if i % 2 == 0 else (b, a, "Boris")
            began = time.monotonic()
            x.say(f"{tag}-{i}.")
            took.append(y.hear(f"{who}: {tag}-{i}.", seconds) - began)
            x.hear(f"✓✓ {tag}-{i}.", seconds)
        q = quantiles(took)
        self.notes.append(f"{tag}: half within {q['p50']} s, worst {q['max']} s")

    def send(self, x, y, who, tag, count, seconds=300):
        """A batch: everything arrived and was acknowledged."""
        texts = [f"{tag}-{i:02}." for i in range(count)]
        x.say(*texts)
        return self.arrive(x, y, who, texts, seconds)

    def arrive(self, x, y, who, texts, seconds=300):
        began = time.monotonic()
        end = began + seconds
        for t in texts:
            y.hear(f"{who}: {t}", max(1, end - time.monotonic()))
        for t in texts:
            x.hear(f"✓✓ {t}", max(1, end - time.monotonic()))
        self.note(f"{len(texts)} messages delivered and acknowledged in", time.monotonic() - began)
        return texts

    def same(self, person, sender, expected):
        """The database has exactly these messages, each once and in order."""
        got = [t for t in person.history(sender) if t in set(expected)]
        if got != expected:
            missing = [t for t in expected if t not in got]
            twice = sorted({t for t in got if got.count(t) > 1})
            raise RuntimeError(f"wrong database: missing {missing[:4]}, twice {twice[:4]}, order {got[:12]}")

    def silence(self, person, text, seconds):
        try:
            person.run.hear(text, seconds)
        except SystemExit:
            return
        raise RuntimeError(f"'{text}' should not have arrived")

    def mailbox(self):
        """The mailbox lives outside the people's namespaces: it has its own internet."""
        secret = subprocess.run([self.args.mailbox, "new"], capture_output=True, text=True, check=True).stdout
        link = subprocess.run([self.args.mailbox, "link"], input=secret, capture_output=True, text=True, check=True).stdout
        place = Place()

        def start():
            box = Program(f"{self.n}-box-{next(NUMBERS)}", str(self.args.mailbox), "run", cwd=self.home,
                          props=[f"NetworkNamespacePath=/run/netns/{place.ns}"])
            self.programs.append(box)
            box.say(secret.strip())
            box.hear("online through Tor", 240)
            return box

        self.programs.append(place)
        return place, link.strip(), start(), start

    def use(self, person, link):
        person.say(f"/mailbox {link}")
        for _ in range(90):
            person.say("/status")
            if "mailbox: works" in person.run.hear("waiting to be sent")[1]:
                return
            time.sleep(2)
        raise RuntimeError("the mailbox did not answer in 3 minutes")

    def close(self):
        for p in self.people:
            if p.run:
                p.run.stop()
            p.place.close()
        for p in self.programs:
            (p.stop if isinstance(p, Program) else p.close)()
        shutil.rmtree(self.home)


# --- cases ---

def ordinary(c):
    a, b = c.pair()
    c.talk(a, b, "t", 10)


def bad_link(spec, count=6):
    def case(c):
        a, b = c.pair()
        a.place.link(spec)
        c.talk(a, b, "t", count, 600)
    return case


def slow_start(c):
    """A start needs the whole list of relays, and over such a link it comes for minutes."""
    a, b = c.pair()
    a.quit()
    a.place.link("tbf rate 64kbit burst 16kb latency 400ms")
    began = time.monotonic()
    a.start(online=False)
    a.hear("online through Tor", 900)
    c.note("online in", time.monotonic() - began)
    a.say("/open 1")
    c.talk(a, b, "t", 2, 600)


def slow_photo(c):
    """A photo got stuck on a slow link and the recipient was killed: neither the photo nor the message after it is lost."""
    a, b = c.pair()
    a.place.link("tbf rate 128kbit burst 16kb latency 400ms")
    write_photo(c.home / "p.png")
    began = time.monotonic()
    a.say(f"/photo {c.home}/p.png", "after")
    time.sleep(30)
    b.kill()
    b.start()
    a.place.link("netem delay 0ms")
    b.hear("Anna: after", 600)
    b.hear("Anna: [photo", 600)
    a.hear("✓✓ [photo", 600)
    c.note("photo and message delivered in", time.monotonic() - began)


def outage(c):
    a, b = c.pair()
    a.place.cut()
    x, y = [f"a-{i}." for i in range(5)], [f"b-{i}." for i in range(5)]
    a.say(*x)
    b.say(*y)
    time.sleep(60)
    a.place.restore()
    c.arrive(a, b, "Anna", x)
    c.arrive(b, a, "Boris", y)


def flapping(c):
    """There is a connection for 20 seconds out of every 40."""
    a, b = c.pair()
    stop = threading.Event()

    def flap():
        while not stop.is_set():
            a.place.cut()
            stop.wait(20)
            a.place.restore()
            stop.wait(20)
    with concurrent.futures.ThreadPoolExecutor(1) as pool:
        flaps = pool.submit(flap)
        try:
            c.send(a, b, "Anna", "t", 5, 900)
            c.send(b, a, "Boris", "u", 5, 900)
        finally:
            stop.set()
        # A network that did not break proves nothing.
        flaps.result()


def bridges(c):
    return [line for line in c.args.bridges.read_text().splitlines() if line.strip()]


def addresses(lines):
    return [re.search(r"(\d+\.\d+\.\d+\.\d+):\d+", line)[1] for line in lines]


def only_bridges(c):
    """Tor is closed from the very start, the way in is only through bridges."""
    a, b = Person(c, "a"), Person(c, "b")
    a.quit()
    a.place.only(addresses(bridges(c)))
    a.start(online=False)
    a.run.hear("cannot be reached", 240)
    began = time.monotonic()
    a.say(f"/bridges {c.args.bridges.resolve()}", "/only-bridges on")
    a.hear("online through Tor", 300)
    c.note("online through a bridge in", time.monotonic() - began)
    c.meet(a, b)
    c.talk(a, b, "t")


def closed_midway(c):
    """Tor was closed in the middle of a conversation; the person adds bridges."""
    a, b = c.pair()
    c.talk(a, b, "before", 2)
    a.place.only(addresses(bridges(c)))
    a.say("closed.")
    a.run.hear("cannot be reached", 900)
    began = time.monotonic()
    a.say(f"/bridges {c.args.bridges.resolve()}")
    c.arrive(a, b, "Anna", ["closed."], 600)
    c.note("alive again after bridges in", time.monotonic() - began)
    c.talk(a, b, "after", 4)


def neighbour(c):
    """Anna has no internet, a neighbour has; he allows, forbids and allows again."""
    a, b = c.pair()
    n = Person(c, "n")
    lan(a.place, n.place)
    a.say("/near on")
    n.say("/near on")
    a.place.cut()
    a.say("one.")
    c.silence(b, "Anna: one.", 90)
    n.say("/share on")
    c.arrive(a, b, "Anna", ["one."], 600)
    c.send(b, a, "Boris", "back", 2, 900)
    n.say("/share off")
    time.sleep(30)
    a.say("two.")
    c.silence(b, "Anna: two.", 120)
    n.say("/share on")
    c.arrive(a, b, "Anna", ["two."], 900)


def other_neighbour(c):
    """Left one neighbour for another in the middle of a batch."""
    a, b = c.pair()
    n, m = Person(c, "n"), Person(c, "m")
    lan(a.place, n.place)
    for p in (a, n, m):
        p.say("/near on")
    for p in (n, m):
        p.say("/share on")
    a.place.cut()
    first = [f"n-{i:02}." for i in range(6)]
    a.say(*first)
    b.hear("Anna: n-00.", 600)
    n.place.cut()
    n.say("/near off")
    lan(a.place, m.place)
    second = [f"m-{i:02}." for i in range(6)]
    a.say(*second)
    c.arrive(a, b, "Anna", second, 1200)
    c.same(b, "Anna", first + second)


def moved(c):
    a, b = c.pair()
    for i in range(3):
        a.place.move()
        c.talk(a, b, f"net{i}", 2)


def killed(c):
    a, b = c.pair()
    texts = [f"t-{i:02}." for i in range(20)]
    a.say(*texts)
    b.hear("Anna: t-03.")
    a.kill()
    a.start()
    b.hear("Anna: t-19.", 300)
    c.same(b, "Anna", texts)


def lost_receipt(c):
    """The message arrived but the acknowledgement did not: the sender was killed at that moment."""
    a, b = c.pair()
    b.place.link("netem delay 1500ms")
    a.say("01.")
    b.hear("Anna: 01.")
    a.kill()
    a.start()
    a.say("/open 1", "02.")
    b.hear("Anna: 02.")
    a.hear("✓✓ 02.")
    c.same(b, "Anna", ["01.", "02."])


def box_lost(c):
    """The mailbox accepted a message and died together with its memory."""
    a, b = c.pair()
    _, link, box, start = c.mailbox()
    c.use(b, link)
    b.say("ready.")
    a.hear("Boris: ready.")
    b.quit()
    time.sleep(5)
    began = time.monotonic()
    a.say("01.")
    a.hear("✓ 01.", 300)
    c.note("in the mailbox in", time.monotonic() - began)
    box.stop()
    start()
    b.start()
    began = time.monotonic()
    b.hear("Anna: 01.", 600)
    a.hear("✓✓ 01.", 600)
    c.note("delivered after the mailbox died in", time.monotonic() - began)
    c.same(b, "Anna", ["01."])


def watch(c, who, text):
    """Open the first story in the list and wait for the whole file."""
    began = time.monotonic()
    got = c.home / f"{next(NUMBERS)}.jpg"
    who.say("/stories", f"/watch 1 {got}")
    who.hear("the story is saved", 600)
    c.note(text, time.monotonic() - began)
    if not got.read_bytes().startswith(b"\xff\xd8"):
        raise RuntimeError("the story was not saved whole")


def seen(c, author, line, seconds=300):
    """Ask the author until the list of their stories becomes this one."""
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        author.say("/stories", "/status")
        author.hear("waiting to be sent", 60)
        if any(line in text for _, text in author.run.seen[-12:]):
            return
        time.sleep(5)
    raise RuntimeError(f"the author has no '{line}'")


def story_direct(c):
    """There is no mailbox: the author's program serves the story. A view, a reply, a reaction, a removal."""
    a, b = c.pair()
    write_photo(c.home / "s.png")
    a.say(f"/story {c.home}/s.png")
    b.hear("Anna: a new story", 300)
    watch(c, b, "loaded without a mailbox in")
    seen(c, a, "seen by 1 of 1, Boris")
    b.say("/answer 1 Where is it?", "/answer 1 👍")
    a.hear("(about the story) Where is it?")
    a.hear("(a reaction to the story) 👍")
    a.say("/unstory 1")
    seen(c, b, "no stories")


def story_box(c):
    """The mailbox serves the story while the author is away; the mailbox loses its memory and the author puts it again."""
    a, b = c.pair()
    _, link, box, start = c.mailbox()
    c.use(a, link)
    write_photo(c.home / "s.png")
    began = time.monotonic()
    a.say(f"/story {c.home}/s.png")
    b.hear("Anna: a new story", 300)
    c.note("in the mailbox and announced in", time.monotonic() - began)
    a.quit()
    watch(c, b, "loaded without the author in")
    box.stop()
    start()
    a.start()
    seen(c, a, "seen by 1 of 1, Boris", 600)
    # Somebody who has not taken it yet finds it in the mailbox that has lost its memory.
    d = Person(c, "d")
    c.meet(a, d, name="Dina")
    a.say(f"/story {c.home}/s.png")
    d.hear("Anna: a new story", 600)
    box = c.programs[-1]
    box.stop()
    start()
    seen(c, a, "seen by 0 of 2", 600)
    time.sleep(300)
    a.quit()
    watch(c, d, "loaded after the mailbox died, without the author, in")


def overtaken(c):
    """Old messages got stuck in a mailbox that is turned off, new ones go directly."""
    a, b = c.pair()
    place, link, _, _ = c.mailbox()
    c.use(b, link)
    b.say("ready.")
    a.hear("Boris: ready.")
    b.quit()
    time.sleep(5)
    old, new = [f"old-{i}." for i in range(5)], [f"new-{i}." for i in range(5)]
    a.say(*old)
    a.hear("✓ old-4.", 300)
    place.cut()
    b.start()
    a.say(*new)
    came = {"new-4.": b.hear("Anna: new-4.", 300)}
    time.sleep(30)
    place.restore()
    began = time.monotonic()
    came |= {t: b.hear(f"Anna: {t}", 600) for t in old + new[:4]}
    c.note("all delivered in", time.monotonic() - began)
    # Those that had been heard before keep the time they came at.
    if max(came[t] for t in old) < min(came[t] for t in new):
        raise RuntimeError("the old letters came first: nothing was overtaken")
    c.same(b, "Anna", old + new)


def apart(c):
    """The two are never online together: messages go through the mailbox, acknowledgements go back through it too."""
    a, b = c.pair()
    _, link, _, _ = c.mailbox()
    c.use(b, link)
    b.say("ready.")
    a.hear("Boris: ready.")
    b.quit()
    time.sleep(5)
    texts = [f"t-{i}." for i in range(8)]
    a.say(*texts)
    for t in texts:
        a.hear(f"✓ {t}", 300)
    a.quit()
    b.start()
    began = time.monotonic()
    for t in texts:
        b.hear(f"Anna: {t}", 300)
    c.note("from the mailbox in", time.monotonic() - began)
    # Its receipts are in the mailbox by now, and from here on nobody but the mailbox can hand them over.
    # shortcut: a minute, the program does not tell when receipts have gone; a slower network needs more.
    time.sleep(60)
    b.quit()
    a.start()
    for t in texts:
        a.hear(f"✓✓ {t}", 300)


def asleep(c):
    """A laptop was closed, taken to another network and opened 10 minutes later."""
    a, b = c.pair()
    b.signal("SIGSTOP")
    b.place.cut()
    texts = [f"t-{i}." for i in range(8)]
    a.say(*texts)
    time.sleep(600)
    b.place.move()
    b.signal("SIGCONT")
    c.arrive(a, b, "Anna", texts, 420)


def both_return(c):
    a, b = c.pair()
    a.place.cut()
    b.place.cut()
    x, y = [f"a-{i:02}." for i in range(30)], [f"b-{i:02}." for i in range(30)]
    a.say(*x)
    b.say(*y)
    time.sleep(90)
    a.place.restore()
    b.place.restore()
    c.arrive(a, b, "Anna", x, 420)
    c.arrive(b, a, "Boris", y, 420)
    c.same(b, "Anna", x)
    c.same(a, "Boris", y)


def removed(c):
    """A deleted contact cannot write any more, a new invitation works."""
    a, b = c.pair()
    b.place.cut()
    a.say("/remove 1")
    b.say("old.")
    b.place.restore()
    b.say("new.")
    c.silence(a, "Boris: ", 180)
    c.meet(a, b)
    b.say("/open 2")
    a.say("/open 2")
    c.talk(a, b, "again", 4)


def restarted_together(c):
    """Both were turned off and on: the conversation goes on by itself."""
    a, b = c.pair()
    a.quit()
    b.quit()
    a.start()
    b.start()
    a.say("/open 1")
    b.say("/open 1")
    c.talk(a, b, "t")


def group(c):
    """Three in a group: strangers get to know each other through the host, and the removed one gets nothing more."""
    a, b, v = (Person(c, n) for n in "abv")
    c.meet(a, b)
    c.meet(a, v, name="Vera")
    a.say("/group Anna Hike")
    a.hear("you lead the group")
    for n, who, name in ((1, b, "Boris"), (2, v, "Vera")):
        a.say(f"/add {n}")
        who.hear("invites you to the group")
        who.say(f"/accept 2 {name}")
        who.hear("you are in the group")
    began = time.monotonic()
    b.say("strangers.")
    v.hear("Boris: strangers.", 600)
    c.note("strangers heard each other in", time.monotonic() - began)
    b.hear("✓✓ strangers.")
    for x, others, who in ((a, (b, v), "Anna"), (b, (a, v), "Boris"), (v, (a, b), "Vera")):
        texts = [f"{x.name}-{i}." for i in range(5)]
        began = time.monotonic()
        x.say(*texts)
        for t in texts:
            for y in others:
                y.hear(f"{who}: {t}")
            x.hear(f"✓✓ {t}")
        c.note(f"5 messages from {who} reached all in", time.monotonic() - began)
    # Removed while the third one is offline: she learns of it later, but she learns.
    v.place.cut()
    a.say("/members")
    number = a.run.hear(". Boris")[1].strip().split(".")[0]
    a.say(f"/kick {number}", "without him.")
    b.hear("you are no longer in the group")
    v.place.restore()
    began = time.monotonic()
    v.hear("no longer in the group: Boris")
    v.hear("Anna: without him.")
    c.note("the returned one learned of the removal and got the message in", time.monotonic() - began)
    v.say("me too.")
    a.hear("Vera: me too.")
    c.silence(b, "too.", 90)
    if any("without him." in line for _, line in b.run.seen):
        raise RuntimeError("the removed one got a group message")


def channel(c):
    """A channel: one reader is the owner's contact, the other is not; both read, one disappears and catches up."""
    a, b, v = (Person(c, n) for n in "abv")
    c.meet(a, b)
    a.say("/channel News")
    a.hear("your channel")
    a.say("old.")
    a.hear("#News: old.")
    a.say("/link")
    link = a.run.hear("msgrch:1:")[1]
    for who, name in ((b, "contact"), (v, "stranger")):
        began = time.monotonic()
        who.say(f"/follow {link}")
        who.hear("#News: old.", 600)
        c.note(f"{name} read the channel after", time.monotonic() - began)
    # The readers have the channel open: they ask once a minute.
    took = []
    for i in range(5):
        began = time.monotonic()
        a.say(f"n-{i}.")
        took += [who.hear(f"#News: n-{i}.", 600) - began for who in (b, v)]
    c.note("a new post reaches readers within", max(took))
    b.say("not mine.")
    b.hear("Only the owner can write here")
    v.place.cut()
    write_photo(c.home / "p.png")
    missed = [f"m-{i:02}." for i in range(12)]
    a.say(*missed, f"/photo {c.home}/p.png")
    b.hear("#News: [photo", 600)
    a.kill()
    a.start()
    v.place.restore()
    began = time.monotonic()
    came = [v.hear(f"#News: {t}", 900) for t in missed]
    v.hear("#News: [photo", 900)
    c.note("the returned one caught up 12 posts and a photo in", time.monotonic() - began)
    # What was heard is already removed from the output: only something shown twice would remain.
    # An answer to a command of ours comes after everything printed before it.
    v.say("/status")
    v.hear("own service:", 60)
    twice = [line for _, line in v.run.seen if line.startswith("#News: ")]
    if came != sorted(came) or twice:
        raise RuntimeError(f"out of order or twice: {twice}")


CASES = {
    "normal link": ordinary,
    "loss 10 %, delay +100 ms": bad_link("netem loss 5% delay 50ms"),
    "loss 20 %, delay +200 ms": bad_link("netem loss 10% delay 100ms"),
    "128 kbit/s": bad_link("tbf rate 128kbit burst 16kb latency 400ms"),
    "start at 64 kbit/s": slow_start,
    "no network for a minute mid-talk": outage,
    "link up 20 s of every 40": flapping,
    "Tor blocked, bridges work": only_bridges,
    "Tor blocked mid-talk": closed_midway,
    "only the neighbour has internet, sharing off and on": neighbour,
    "moved to another neighbour": other_neighbour,
    "network changed three times": moved,
    "killed amid a batch of 20": killed,
    "killed before the receipt": lost_receipt,
    "mailbox died with a message": box_lost,
    "story without a mailbox": story_direct,
    "story in the mailbox, author away, mailbox died": story_box,
    "new messages overtook old": overtaken,
    "never online together": apart,
    "laptop slept 10 minutes, new network": asleep,
    "both return at once, 30 messages each": both_return,
    "removed contact keeps writing": removed,
    "photo on a slow link, recipient killed": slow_photo,
    "both restarted": restarted_together,
    "group of three, one removed": group,
    "channel and two readers": channel,
}


def attempt(title, args):
    case, began = Case(args), time.monotonic()
    try:
        CASES[title](case)
        result = "YES"
    except (Exception, SystemExit) as e:  # noqa: BLE001 — any failure of a case is recorded and we go on
        result = "NO "
        case.notes.append(f"{type(e).__name__}: {str(e)[:600]}")
    finally:
        case.close()
    print(f"{result} {title} ({time.monotonic() - began:.0f} s): {'; '.join(case.notes)}", flush=True)
    return result == "YES"


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("mailbox", type=pathlib.Path)
    p.add_argument("--bridges", type=pathlib.Path)
    p.add_argument("--only", nargs="*", default=[])
    p.add_argument("--parallel", type=int, default=4)
    args = p.parse_args()
    args.mailbox = args.mailbox.resolve()
    titles = [t for t in CASES if not args.only or any(w in t for w in args.only)]
    if not args.bridges:
        titles = [t for t in titles if CASES[t] not in (only_bridges, closed_midway)]
    if not titles:
        sys.exit("no case has such a name")
    forward = pathlib.Path("/proc/sys/net/ipv4/ip_forward")
    before = forward.read_text()
    nat = "POSTROUTING -s 10.77.0.0/16 ! -o mlab+ -j MASQUERADE"
    try:
        forward.write_text("1")
        fw("-N MSGRLAB", "-I FORWARD -j MSGRLAB", f"-t nat -A {nat}")
        with ThreadPoolExecutor(args.parallel) as pool:
            good = sum(pool.map(lambda t: attempt(t, args), titles))
        print(f"{good} of {len(titles)}")
    finally:
        forward.write_text(before)
        # Whatever was set up before a failure goes, one piece at a time.
        for rule in ("-D FORWARD -j MSGRLAB", "-F MSGRLAB", "-X MSGRLAB", f"-t nat -D {nat}"):
            sh(f"iptables -w {rule}", check=False)
        for line in sh("ip -o link show type bridge").splitlines():
            if (name := line.split(": ")[1]).startswith("mlabbr"):
                sh(f"ip link del {name}", check=False)
    sys.exit(good != len(titles))


if __name__ == "__main__":
    main()
