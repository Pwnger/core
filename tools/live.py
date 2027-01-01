#!/usr/bin/env python3
"""Check and measurements on the real Tor network: two console clients and a mailbox on this machine.

    cargo build --release        # here and in linux-client, which lies next to this repository
    python3 tools/live.py target/release/pwnger-mailbox [--burst 100 1000] [--idle 600]

Every program is a systemd service of its own with traffic accounting, so root is needed. The result of every step
is a JSON line. Time is counted by one clock, and the path of the messages is real: through Tor relays.
"""

import argparse
import json
import os
import pathlib
import queue
import shutil
import subprocess
import tempfile
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
CLI = pathlib.Path(os.environ.get("MSGR_CLI", ROOT.parent / "linux-client/target/release/pwnger-cli"))


class Program:
    """A program with accounting of traffic, memory and processor."""

    def __init__(self, name, *command, cwd, props=()):
        self.unit = f"msgrlive-{os.getpid()}-{name}"
        self.out = subprocess.Popen(
            ["systemd-run", "--quiet", "--pipe", "--wait", "--collect", f"--unit={self.unit}",
             "-p", "IPAccounting=yes", "-p", "MemoryAccounting=yes", "-p", "CPUAccounting=yes",
             "-p", f"WorkingDirectory={cwd}", "-E", "MSGR_PASSWORD=bench", "-E", "LC_ALL=C.UTF-8",
             "-E", f"PATH={os.environ['PATH']}", *(x for p in props for x in ("-p", p)), *command],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, bufsize=1)
        self.lines, self.seen = queue.Queue(), []
        threading.Thread(target=self._read, daemon=True).start()

    def _read(self):
        for line in self.out.stdout:
            self.lines.put((time.monotonic(), line.rstrip("\n")))

    def say(self, line):
        self.out.stdin.write(line + "\n")
        self.out.stdin.flush()

    def hear(self, text, seconds=300):
        """Waits for a line with this text: when it came and which one."""
        end = time.monotonic() + seconds
        while True:
            for i, (at, line) in enumerate(self.seen):
                if text in line:
                    del self.seen[i]
                    return at, line
            try:
                self.seen.append(self.lines.get(timeout=max(0, end - time.monotonic())))
            except queue.Empty:
                raise SystemExit(f"{self.unit}: no '{text}' within {seconds} s, got: "
                                 f"{[line for _, line in self.seen[-9:]]}")

    def use(self):
        """Used since the start: bytes there and back, processor, memory."""
        names = "IPIngressBytes,IPEgressBytes,CPUUsageNSec,MemoryCurrent"
        shown = subprocess.run(["systemctl", "show", self.unit, "-p", names],
                               capture_output=True, text=True, check=True).stdout
        v = dict(line.split("=") for line in shown.split())
        # shortcut: MemoryCurrent also counts files in tmpfs, that is the Tor state; that is what is needed.
        return {"in": int(v["IPIngressBytes"]), "out": int(v["IPEgressBytes"]),
                "cpu_s": int(v["CPUUsageNSec"]) / 1e9, "ram_mb": int(v["MemoryCurrent"]) / 1e6}

    def stop(self):
        subprocess.run(["systemctl", "stop", self.unit], check=False, capture_output=True)
        self.out.wait()


def spent(before, after):
    out = {k: round(after[k] - before[k], 2) for k in ("in", "out", "cpu_s")}
    return out | {"ram_mb": round(after["ram_mb"], 1)}


def report(step, **values):
    print(json.dumps({"step": step, "at": round(time.time())} | values, ensure_ascii=False), flush=True)


def quantiles(all_):
    all_ = sorted(all_)
    at = lambda q: round(all_[min(len(all_) - 1, int(len(all_) * q))], 2)
    return {"p50": at(.5), "p95": at(.95), "max": at(1)}


def positive(text, least=1):
    count = int(text)
    if count < least:
        raise argparse.ArgumentTypeError(f"at least {least}")
    return count


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("mailbox", type=lambda p: pathlib.Path(p).resolve())
    p.add_argument("--texts", type=positive, default=20, help="messages one at a time in each direction")
    p.add_argument("--burst", type=positive, nargs="*", default=[100], help="this many messages in a row")
    p.add_argument("--idle", type=lambda text: positive(text, 0), default=0, help="this many seconds of silence")
    args = p.parse_args()
    # The database lies in memory: the disk speed has nothing to do with it.
    home = pathlib.Path(tempfile.mkdtemp(prefix="msgrlive-", dir="/dev/shm"))
    running = {}

    def client(name):
        running[name] = c = Program(name, str(CLI), f"{home}/{name}.db", cwd=home)
        began = time.monotonic()
        if not (home / f"{name}.db").exists():
            c.say("")
        ready = c.hear("online through Tor")[0] - began
        return c, round(ready, 2)

    try:
        secret = subprocess.run([args.mailbox, "new"], capture_output=True, text=True, check=True).stdout
        link = subprocess.run([args.mailbox, "link"], input=secret, capture_output=True, text=True,
                              check=True).stdout.strip()
        began = time.monotonic()
        running["box"] = box = Program("box", str(args.mailbox.resolve()), "run", cwd=home)
        box.say(secret.strip())
        report("mailbox online", s=round(box.hear("online through Tor")[0] - began, 2))

        (a, at), (b, bt) = client("a"), client("b")
        report("clients online", a_s=at, b_s=bt)
        began = time.monotonic()
        a.say("/invite Boris")
        invite = a.hear("msgr:2:")[1]
        b.say(f"/join {invite} Anna")
        met = [a.hear("connected: Boris", 600)[0] - began, b.hear("connected: Anna", 600)[0] - began]
        report("met", s=[round(t, 2) for t in met])

        there, back = [], []
        for i in range(args.texts):
            for (x, y, who) in ((a, b, "Anna"), (b, a, "Boris")):
                text = f"m{i}{who[0]}."
                began = time.monotonic()
                x.say(text)
                there.append(y.hear(f"{who}: {text}")[0] - began)
                back.append(x.hear(f"✓✓ {text}")[0] - began)
        report("one by one", count=len(there), delivered=quantiles(there), acknowledged=quantiles(back))

        photo = home / "photo.png"
        write_photo(photo)
        began = time.monotonic()
        a.say(f"/photo {photo}")
        at, first = b.hear("[photo")
        report("photo", kb=round(photo.stat().st_size / 1000), s=round(at - began, 2))
        # Taken from the output, so that below only the second photo can answer.
        a.hear("✓✓ [photo")
        a.seen.clear()

        for count in args.burst:
            before = a.use(), b.use()
            began = time.monotonic()
            for i in range(count):
                a.say(f"n{count}-{i}.")
            last = max(b.hear(f"Anna: n{count}-{i}.", 1800)[0] for i in range(count))
            acked = max(a.hear(f"✓✓ n{count}-{i}.", 1800)[0] for i in range(count))
            report("in a row", count=count, delivered_s=round(last - began, 2), acknowledged_s=round(acked - began, 2),
                   sender=spent(before[0], a.use()), receiver=spent(before[1], b.use()))

        if args.idle:
            before = a.use(), b.use(), box.use()
            time.sleep(args.idle)
            report("silence", s=args.idle, a=spent(before[0], a.use()), b=spent(before[1], b.use()),
                   box=spent(before[2], box.use()))

        # Boris sets up a mailbox and turns off. Anna writes and turns off too: they are never online together.
        b.say(f"/mailbox {link}")
        b.say("I have a mailbox")
        b.hear("✓✓ I have a mailbox")
        until_status(b, "mailbox: works")
        b.stop()
        time.sleep(3)
        began = time.monotonic()
        a.say("while you were away")
        a.say(f"/photo {photo}")
        for text in ("✓ while you were away", "✓ [photo"):
            a.hear(text, 900)
        report("in the mailbox", s=round(time.monotonic() - began, 2), box=box.use())
        # The mark of the photo comes when all its pieces are there.
        time.sleep(60)
        a.stop()
        b, bt = client("b")
        began = time.monotonic()
        got = [b.hear("Anna: while you were away", 600)[0] - began]
        # After a start the program shows the earlier photo too.
        while (seen := b.hear("[photo", 900))[1] == first:
            pass
        got.append(seen[0] - began)
        report("taken from the mailbox", online_s=bt, s=[round(t, 2) for t in got])
        report("total", b=b.use(), box=box.use())
    finally:
        for program in running.values():
            program.stop()
        shutil.rmtree(home)


def until_status(client, text):
    for _ in range(60):
        client.say("/status")
        if text in client.hear("waiting to be sent")[1]:
            return
        time.sleep(2)
    raise SystemExit(f"no state '{text}'")


def write_photo(path):
    """A picture with noise: it compresses badly, like a real photo."""
    import struct
    import zlib
    side = 700
    raw = b"".join(b"\0" + os.urandom(side * 3) for _ in range(side))
    chunk = lambda kind, data: (struct.pack(">I", len(data)) + kind + data
                                + struct.pack(">I", zlib.crc32(kind + data)))
    path.write_bytes(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0))
                     + chunk(b"IDAT", zlib.compress(raw)) + chunk(b"IEND", b""))


if __name__ == "__main__":
    main()
