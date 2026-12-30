"""Draws the protocol diagram for the README in both languages:
    python3 docs/img/protocol.py    ->  protocol.svg, protocol.ru.svg"""
import html
import pathlib

RU = {
    "title": "Как письмо идёт от Анны к Борису",
    "sub": "Своих серверов нет: у каждого — своя служба в сети Tor. Никто на пути не знает сразу обоих.",
    "anna": "Анна", "boris": "Борис", "tor": "узлы Tor", "meet": "Место встречи", "box": "Ящик Бориса",
    "both": "Оба в сети: письмо идёт прямо",
    "away": "Бориса нет: письмо ждёт у Анны, а если у Бориса есть ящик — в ящике",
    "notes": {
        "a": ["Первый видит адрес", "Анны, но не знает,", "кому письмо"],
        "m": ["Случайный узел:", "не знает ни Анны,", "ни Бориса"],
        "b": ["Последний видит адрес", "Бориса, но не знает,", "от кого письмо"],
        "box": ["Чья-то программа, почта", "только в памяти. Не знает,", "кто пишет и что"],
    },
    "same": ["путь такой же,", "с местом встречи"], "later": ["Борис заберёт,", "когда вернётся"],
    "legend": ["слои Tor: каждый узел снимает свой", "само письмо: ключ только у Бориса"], "legend_w": 340,
    "alt_title": "Если путь закрыли, есть следующий",
    "alt": [("Tor напрямую", ["без настройки"]), ("Мост", ["свой, строкой", "или QR-кодом"]),
            ("Люди рядом", ["по Wi-Fi и Bluetooth", "к чужому интернету,", "если хозяин разрешил"]), ("Файл", ["вручную: флешкой", "или как угодно ещё"])],
    "desc": "Письмо идёт от Анны через цепочку узлов Tor к месту встречи, а оттуда через другую цепочку к Борису. "
            "Если Бориса нет в сети, письмо ждёт в почтовом ящике Бориса.",
}
EN = {
    "title": "How a letter travels from Anna to Boris",
    "sub": "There are no servers of ours: everyone has their own service in the Tor network. Nobody on the way knows both.",
    "anna": "Anna", "boris": "Boris", "tor": "Tor nodes", "meet": "Meeting point", "box": "Boris's mailbox",
    "both": "Both are online: the letter goes directly",
    "away": "Boris is away: the letter waits with Anna, or in the mailbox if Boris has one",
    "notes": {
        "a": ["The first one sees", "Anna's address, not", "who the letter is for"],
        "m": ["A random node:", "knows neither Anna", "nor Boris"],
        "b": ["The last one sees", "Boris's address, not", "who the letter is from"],
        "box": ["Someone's program, mail", "only in memory. Does not", "know who writes or what"],
    },
    "same": ["the same kind of path,", "with a meeting point"], "later": ["Boris collects it", "on returning"],
    "legend": ["Tor layers: each node removes its own", "the letter itself: only Boris has the key"], "legend_w": 340,
    "alt_title": "If a path is blocked, there is another",
    "alt": [("Tor directly", ["nothing to set up"]), ("Bridge", ["your own, as a line", "or a QR code"]),
            ("People nearby", ["over Wi-Fi and Bluetooth", "to someone's internet,", "if they allow it"]), ("File", ["by hand: a USB stick", "or any other way"])],
    "desc": "A letter goes from Anna through a chain of Tor nodes to a meeting point, and from there through another chain to Boris. "
            "If Boris is offline, the letter waits in Boris's mailbox.",
}
STYLE = """
.bg{fill:#fff;stroke:#dcdcdc} .box{fill:#f5f6f8;stroke:#c9ccd1} .ink{fill:#191919} .soft{fill:#595959} .wire{stroke:#a9adb4;stroke-width:2;fill:none}
.dot{fill:#257de0} .letter{fill:#6a4ce2} .ring{fill:none;stroke:#257de0;stroke-width:3} .hole{fill:#fff}
text{font-family:system-ui,-apple-system,"Segoe UI",Roboto,"Noto Sans",Arial,sans-serif}
@media (prefers-color-scheme:dark){.bg{fill:#191919;stroke:#383838} .box{fill:#26282b;stroke:#4a4d52} .ink{fill:#efefef} .soft{fill:#b4b4b4}
.wire{stroke:#6d7178} .dot{fill:#338ced} .ring{stroke:#338ced} .letter{fill:#9887ef} .hole{fill:#191919}}
@media (prefers-reduced-motion:reduce){.move{display:none}}
"""
X = {"anna": 82, "a": 256, "m": 440, "b": 624, "boris": 798}
W, H, NEAR, FAR = 880, 640, 150, 326


def draw(t):
    out = []
    add = lambda s: out.append(s)
    text = lambda x, y, s, size=14, kind="soft", anchor="middle", weight=400: add(
        f'<text class="{kind}" x="{x}" y="{y}" font-size="{size}" font-weight="{weight}" text-anchor="{anchor}">{html.escape(s)}</text>')

    def node(x, y, name, w):
        add(f'<rect class="box" x="{x - w / 2}" y="{y - 22}" width="{w}" height="44" rx="10"/>')
        text(x, y + 5, name, 15, "ink", weight=600)

    def lines(x, y, all_):
        for i, line in enumerate(all_):
            text(x, y + 18 * i, line, 13.5)

    def letter(path, points, times, layers, seconds):
        """The letter travels along the wire; each node takes off its Tor layer, on Boris's circuit they are put on again."""
        move = f'dur="{seconds}s" repeatCount="indefinite"'
        keys = ";".join(map(str, times))
        add(f'<g class="move"><animateMotion {move} calcMode="linear" path="{path}" keyPoints="{";".join(map(str, points))}" keyTimes="{keys}"/>'
            '<circle class="hole" r="18"/>')
        for i, r in enumerate((7.5, 11.5, 15.5)):
            shown = ";".join("1" if n > i else "0" for n in layers)
            add(f'<circle class="ring" r="{r}"><animate attributeName="opacity" {move} calcMode="discrete" values="{shown}" keyTimes="{keys}"/></circle>')
        add('<circle class="letter" r="5"/></g>')

    add(f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {W} {H}" role="img" aria-labelledby="t d"><title id="t">{html.escape(t["title"])}</title>'
        f'<desc id="d">{html.escape(t["desc"])}</desc><style>{STYLE}</style><rect class="bg" x=".5" y=".5" width="{W - 1}" height="{H - 1}" rx="14"/>')
    text(28, 40, t["title"], 22, "ink", "start", 700)
    text(28, 65, t["sub"], 14.5, "soft", "start")
    text(28, 106, t["both"], 16, "ink", "start", 600)
    text(28, 282, t["away"], 16, "ink", "start", 600)
    length = X["boris"] - X["anna"]
    for y, middle in ((NEAR, "meet"), (FAR, "box")):
        path = f'M{X["anna"]} {y}H{X["boris"]}'
        add(f'<path class="wire" d="{path}"/>')
        hops = [X[c] + dx for c in ("a", "b") for dx in (-42, 0, 42)]
        for x in hops:
            add(f'<circle class="hole" cx="{x}" cy="{y}" r="9"/><circle class="dot" cx="{x}" cy="{y}" r="6"/>')
        stops = [(x - X["anna"]) / length for x in hops]
        points = [0, *stops[:3], .5, .5, *stops[3:], 1, 1]
        # Even speed on the way; in the box the letter lies, and at the meeting point it does not linger.
        rest, end = (.3 if middle == "box" else .02), .08
        go = 1 - rest - end
        times = [round(p * go + (rest if i > 4 else 0), 4) for i, p in enumerate(points)]
        times[-1] = 1
        # The number of layers after each point is shown: our own three are off by the middle, the second circuit puts on new
        # ones.
        letter(path, [round(p, 4) for p in points], times, [3, 2, 1, 0, 0, 0, 1, 2, 3, 0, 0], 9 if middle == "meet" else 13)
        node(X["anna"], y, t["anna"], 108)
        node(X["boris"], y, t["boris"], 108)
        node(X["m"], y, t[middle], 158)
        for c in ("a", "b"):
            text(X[c], y - 18, t["tor"], 13.5)
    for c in ("a", "m", "b"):
        lines(X[c], NEAR + 44, t["notes"][c])
    lines(X["m"], FAR + 44, t["notes"]["box"])
    lines(X["a"], FAR + 44, t["same"])
    lines(X["b"], FAR + 44, t["later"])
    y = 432
    for i, name in enumerate(t["legend"]):
        x = 40 + i * t["legend_w"]
        add(f'<circle class="{"letter" if i else "ring"}" cx="{x}" cy="{y}" r="{5 if i else 6}"/>')
        text(x + 14, y + 5, name, 13.5, "soft", "start")
    add(f'<path class="wire" style="stroke-width:1" d="M28 458H{W - 28}"/>')
    text(28, 490, t["alt_title"], 17, "ink", "start", 600)
    w = 194
    for i, (name, about) in enumerate(t["alt"]):
        left = 28 + i * (w + 16)
        add(f'<rect class="box" x="{left}" y="508" width="{w}" height="100" rx="10"/>')
        text(left + w / 2, 533, name, 16, "ink", weight=600)
        for j, line in enumerate(about):
            text(left + w / 2, 575 + 18 * (j - (len(about) - 1) / 2), line, 13.5)
    add("</svg>")
    return "".join(out) + "\n"


here = pathlib.Path(__file__).parent
(here / "protocol.svg").write_text(draw(EN))
(here / "protocol.ru.svg").write_text(draw(RU))
