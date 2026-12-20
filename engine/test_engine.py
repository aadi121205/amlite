#!/usr/bin/env python3
"""Protocol conformance tests for engine/engine.py.

    python3 -I engine/test_engine.py            # all tests
    python3 -I engine/test_engine.py -k mock    # only tests whose name contains "mock"
    AMLITE_SKIP_REAL=1 python3 -I engine/test_engine.py   # skip QtWebEngine tests

Real-engine tests run with QT_QPA_PLATFORM=offscreen and a throwaway HOME /
XDG_* dirs, so the user's config and engine profile are never touched.  The
invalid-token test needs network access to js-cdn.music.apple.com.
"""

import base64
import http.server
import json
import os
import queue
import shutil
import subprocess
import sys
import tempfile
import threading
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
ENGINE = os.path.join(HERE, "engine.py")
STATES = {"none", "loading", "playing", "paused", "stopped", "ended", "waiting", "seeking", "completed"}
ITEM_KEYS = {"id", "type", "name", "artist", "album", "artworkUrl", "durationMs", "isrc", "genres",
             "artistId", "albumId", "url", "catalogId", "trackNumber", "discNumber", "composer",
             "releaseDate", "explicit", "audioTraits"}


class Fail(AssertionError):
    pass


def check(cond, msg):
    if not cond:
        raise Fail(msg)


def is_num(x):
    return isinstance(x, (int, float)) and not isinstance(x, bool)


def validate_item(it, where):
    if it is None:
        return
    check(isinstance(it, dict), "%s: item not an object" % where)
    check(isinstance(it.get("id"), str) and it["id"], "%s: item.id missing" % where)
    unknown = set(it) - ITEM_KEYS
    check(not unknown, "%s: unknown item keys %s" % (where, unknown))
    for k in ("name", "artist", "album", "artworkUrl", "isrc", "artistId", "albumId", "url", "type"):
        if k in it and it[k] is not None:
            check(isinstance(it[k], str), "%s: item.%s not a string" % (where, k))
    if "artworkUrl" in it:
        check("{w}x{h}" in it["artworkUrl"], "%s: artworkUrl not a {w}x{h} template" % where)
    if "durationMs" in it:
        check(is_num(it["durationMs"]), "%s: durationMs not numeric" % where)
    if "genres" in it:
        check(isinstance(it["genres"], list), "%s: genres not a list" % where)


def validate_line(obj):
    """Schema check for every line the engine prints."""
    check(isinstance(obj, dict), "line is not an object: %r" % obj)
    if "id" in obj:
        check(isinstance(obj["id"], int), "response id not int")
        check(obj.get("ok") in (True, False), "response without ok bool")
        if obj["ok"]:
            check("data" in obj, "ok response without data")
        else:
            check(isinstance(obj.get("error"), str) and obj["error"], "error response without message")
        return
    ev = obj.get("event")
    check(isinstance(ev, str), "line is neither response nor event: %r" % obj)
    if ev == "ready":
        check(isinstance(obj.get("authorized"), bool), "ready.authorized")
        check(isinstance(obj.get("storefront"), str), "ready.storefront")
        check(isinstance(obj.get("version"), str), "ready.version")
        if "quality" in obj:
            check(obj["quality"] in ("high", "standard"), "ready.quality %r" % obj["quality"])
        if "crossfade" in obj:
            check(is_num(obj["crossfade"]) and 0 <= obj["crossfade"] <= 12, "ready.crossfade %r" % obj["crossfade"])
    elif ev == "auth":
        check(isinstance(obj.get("authorized"), bool), "auth.authorized")
    elif ev == "state":
        check(obj.get("state") in STATES, "bad state %r" % obj.get("state"))
    elif ev == "time":
        check(is_num(obj.get("position")) and is_num(obj.get("duration")), "time fields")
    elif ev == "item":
        check("item" in obj, "item event without item")
        validate_item(obj["item"], "item event")
    elif ev == "queue":
        check(isinstance(obj.get("position"), int) and isinstance(obj.get("length"), int), "queue fields")
    elif ev == "volume":
        check(is_num(obj.get("value")), "volume.value")
    elif ev == "error":
        check(isinstance(obj.get("message"), str) and isinstance(obj.get("fatal"), bool), "error fields")
    elif ev == "log":
        check(isinstance(obj.get("message"), str), "log.message")
    else:
        raise Fail("unknown event %r" % ev)


class Engine:
    def __init__(self, args=(), env=None):
        self.p = subprocess.Popen(
            [sys.executable, "-I", ENGINE] + list(args),
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            env=env, bufsize=0,
        )
        self.lines = queue.Queue()
        self.events = []        # every event seen, (monotonic_time, obj)
        self.responses = {}
        self.bad = []
        self.stderr = []
        self.next_id = 1
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=self._read_err, daemon=True).start()

    def _read(self):
        for raw in self.p.stdout:
            try:
                obj = json.loads(raw.decode("utf-8"))
                validate_line(obj)
            except Exception as e:
                self.bad.append("%s: %r" % (e, raw[:300]))
                continue
            self.lines.put((time.monotonic(), obj))
        self.lines.put(None)

    def _read_err(self):
        for raw in self.p.stderr:
            self.stderr.append(raw.decode("utf-8", "replace"))

    def _pump(self, timeout):
        try:
            item = self.lines.get(timeout=timeout)
        except queue.Empty:
            return False
        if item is None:
            self.lines.put(None)
            raise Fail("engine stdout closed (rc=%s); stderr tail:\n%s"
                       % (self.p.poll(), "".join(self.stderr[-15:])))
        t, obj = item
        if "id" in obj:
            check(obj["id"] not in self.responses, "duplicate response for id %s" % obj["id"])
            self.responses[obj["id"]] = obj
        else:
            self.events.append((t, obj))
        return True

    def send_raw(self, text):
        self.p.stdin.write(text.encode() + b"\n")
        self.p.stdin.flush()

    def request(self, cmd, timeout=10, **fields):
        rid = self.next_id
        self.next_id += 1
        req = {"id": rid, "cmd": cmd}
        req.update(fields)
        self.send_raw(json.dumps(req))
        deadline = time.monotonic() + timeout
        while rid not in self.responses:
            left = deadline - time.monotonic()
            check(left > 0, "no response to %s (id %d) within %ss" % (cmd, rid, timeout))
            self._pump(left)
        r = self.responses[rid]
        check(r["id"] == rid, "id not echoed")
        return r

    def ok(self, cmd, **fields):
        r = self.request(cmd, **fields)
        check(r["ok"], "%s failed: %s" % (cmd, r.get("error")))
        return r["data"]

    def wait_event(self, name, pred=lambda e: True, timeout=10, since=0):
        """First event named `name` matching pred at index >= since."""
        deadline = time.monotonic() + timeout
        i = since
        while True:
            while i < len(self.events):
                ev = self.events[i][1]
                i += 1
                if ev["event"] == name and pred(ev):
                    return ev
            left = deadline - time.monotonic()
            check(left > 0, "timed out waiting for %s event; got %s"
                  % (name, [e["event"] for _, e in self.events[since:]][-20:]))
            self._pump(min(left, 0.2))

    def drain(self, secs):
        end = time.monotonic() + secs
        while time.monotonic() < end:
            try:
                self._pump(max(0.01, end - time.monotonic()))
            except Fail:
                return

    def mark(self):
        return len(self.events)

    def evs(self, name, since=0):
        return [e for _, e in self.events[since:] if e["event"] == name]

    def finish(self, timeout=15):
        """Send quit, expect ok response and clean exit."""
        r = self.request("quit", timeout=timeout)
        check(r["ok"], "quit not ok")
        try:
            rc = self.p.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.kill()
            raise Fail("engine did not exit after quit")
        check(rc == 0, "engine exit code %s" % rc)
        self.assert_clean()

    def assert_clean(self):
        time.sleep(0.05)
        check(not self.bad, "invalid stdout lines: %s" % self.bad[:3])
        err = "".join(self.stderr)
        check("Traceback" not in err and "Fatal Python error" not in err,
              "python error on stderr:\n" + err[-2000:])

    def kill(self):
        if self.p.poll() is None:
            self.p.kill()
            self.p.wait()


# ---------------------------------------------------------------------------
# mock tests
# ---------------------------------------------------------------------------

def mock_engine(*extra):
    e = Engine(["--mock"] + list(extra))
    ready = e.wait_event("ready", timeout=10)
    check(ready["authorized"] is True and ready["storefront"] == "us", "mock ready fields")
    return e


def test_mock_api():
    e = mock_engine()
    try:
        sf = "{{storefrontId}}"
        d = e.ok("api", path="/v1/catalog/%s/search" % sf,
                 params={"term": "a", "types": "songs,albums,artists,playlists", "limit": 3})
        for t in ("songs", "albums", "artists", "playlists"):
            check(t in d["results"], "search missing %s" % t)
            check(1 <= len(d["results"][t]["data"]) <= 3, "search limit for %s" % t)
            check(d["results"][t]["data"][0]["type"] == t, "search %s type" % t)
        song = d["results"]["songs"]["data"][0]
        a = song["attributes"]
        for k in ("name", "artistName", "albumName", "artwork", "durationInMillis", "isrc", "genreNames",
                  "playParams", "url"):
            check(k in a, "song attribute %s missing" % k)
        check("{w}x{h}" in a["artwork"]["url"], "artwork template")
        check(song["relationships"]["artists"]["data"][0]["type"] == "artists", "song artists rel")
        d2 = e.ok("api", path="/v1/catalog/us/search", params={"term": "zzzzqqq", "types": "songs"})
        check(d2["results"] == {}, "empty search should give empty results")
        check(not e.request("api", path="/v1/catalog/us/search", params={})["ok"], "search without term")

        lib = e.ok("api", path="/v1/me/library/songs", params={"limit": 5})
        check(len(lib["data"]) == 5 and lib["data"][0]["type"] == "library-songs", "library songs")
        check(lib["meta"]["total"] > 5 and "next" in lib, "library paging")
        check(lib["data"][0]["attributes"]["playParams"]["catalogId"], "library catalogId")
        lib2 = e.ok("api", path="/v1/me/library/songs", params={"limit": 5, "offset": 5})
        check(lib2["data"][0]["id"] != lib["data"][0]["id"], "library offset")
        albums = e.ok("api", path="/v1/me/library/albums")
        check(albums["data"][0]["type"] == "library-albums", "library albums")
        pls = e.ok("api", path="/v1/me/library/playlists")
        check(pls["data"][0]["type"] == "library-playlists", "library playlists")
        pid = pls["data"][0]["id"]
        tr = e.ok("api", path="/v1/me/library/playlists/%s/tracks" % pid)
        check(len(tr["data"]) >= 8, "playlist tracks")
        check(not e.request("api", path="/v1/me/library/playlists/p.nope/tracks")["ok"], "bad playlist 404")

        alb_id = d["results"]["albums"]["data"][0]["id"]
        alb = e.ok("api", path="/v1/catalog/%s/albums/%s" % (sf, alb_id))
        tracks = alb["data"][0]["relationships"]["tracks"]["data"]
        check(len(tracks) == alb["data"][0]["attributes"]["trackCount"], "album tracks relationship")

        lyr = None
        for t in tracks:
            r = e.request("api", path="/v1/catalog/%s/songs/%s/lyrics" % (sf, t["id"]))
            if r["ok"]:
                lyr = r["data"]
                break
        check(lyr is not None, "no lyrics for any album track")
        ttml = lyr["data"][0]["attributes"]["ttml"]
        check(ttml.startswith("<tt") and "<p begin=" in ttml and 'itunes:timing="Line"' in ttml, "ttml")

        rec = e.ok("api", path="/v1/me/recent/played/tracks")
        check(rec["data"] and rec["data"][0]["type"] == "songs", "recent played")
        hr = e.ok("api", path="/v1/me/history/heavy-rotation")
        check(hr["data"], "heavy rotation")
        art = d["results"]["artists"]["data"][0]["id"]
        sim = e.ok("api", path="/v1/catalog/%s/artists/%s/view/similar-artists" % (sf, art))
        check(sim["data"] and all(x["type"] == "artists" and x["id"] != art for x in sim["data"]), "similar")
        top = e.ok("api", path="/v1/catalog/%s/artists/%s/view/top-songs" % (sf, art))
        check(top["data"] and top["data"][0]["attributes"]["artistName"], "top songs")
        recs = e.ok("api", path="/v1/me/recommendations")
        check(recs["data"][0]["type"] == "personal-recommendation"
              and recs["data"][0]["relationships"]["contents"]["data"], "recommendations")

        r = e.request("api", path="/v1/does/not/exist")
        check(not r["ok"] and "404" in r["error"], "unknown path must be ok:false")
        r = e.request("api", path="no-slash")
        check(not r["ok"], "relative path must fail")
        e.finish()
    finally:
        e.kill()


def test_mock_auth():
    e = Engine(["--mock", "--unauthorized"])
    try:
        ready = e.wait_event("ready")
        check(ready["authorized"] is False, "unauthorized ready")
        r = e.request("api", path="/v1/me/library/songs")
        check(not r["ok"] and "401" in r["error"], "library needs auth")
        m = e.mark()
        check(e.ok("authorize") == {"authorized": True}, "authorize data")
        check(e.wait_event("auth", since=m)["authorized"] is True, "auth event")
        e.ok("api", path="/v1/me/library/songs")
        m = e.mark()
        check(e.ok("unauthorize") == {}, "unauthorize data")
        check(e.wait_event("auth", since=m)["authorized"] is False, "auth false event")
        e.finish()
    finally:
        e.kill()


def test_mock_playback():
    e = mock_engine()
    try:
        albums = e.ok("api", path="/v1/me/library/albums")["data"]
        lib_alb = albums[0]["id"]
        m = e.mark()
        check(e.ok("setQueue", kind="album", ids=[lib_alb], startIndex=1) == {}, "setQueue data")
        st = e.wait_event("state", lambda x: x["state"] == "playing", since=m)
        it = e.wait_event("item", since=m)["item"]
        q = e.wait_event("queue", since=m)
        check(q["position"] == 1 and q["length"] >= 6, "queue after setQueue: %r" % q)
        validate_item(it, "now playing")
        for k in ("name", "artist", "album", "artworkUrl", "durationMs", "isrc", "genres", "artistId",
                  "albumId", "url"):
            check(k in it, "item missing %s" % k)

        # time advances in real time, at ~4 Hz
        m = e.mark()
        e.drain(2.0)
        times = e.evs("time", m)
        check(5 <= len(times) <= 10, "expected ~8 time events in 2 s, got %d" % len(times))
        adv = times[-1]["position"] - times[0]["position"]
        check(1.2 <= adv <= 2.2, "time advanced %.2f s in ~2 s" % adv)
        ts = [t for t, ev in e.events[m:] if ev["event"] == "time"]
        check(min(b - a for a, b in zip(ts, ts[1:])) > 0.15, "time events faster than ~4 Hz")

        gq = e.ok("getQueue")
        check(gq["position"] == 1 and len(gq["items"]) == q["length"], "getQueue")
        for x in gq["items"]:
            validate_item(x, "getQueue")
        check(gq["items"][1]["id"] == it["id"], "getQueue current item")

        m = e.mark()
        e.ok("next")
        it2 = e.wait_event("item", since=m)["item"]
        check(it2["id"] == gq["items"][2]["id"], "next item")
        check(e.wait_event("queue", since=m)["position"] == 2, "queue position after next")
        m = e.mark()
        e.ok("previous")
        check(e.wait_event("item", since=m)["item"]["id"] == it["id"], "previous item")
        m = e.mark()
        e.ok("changeToIndex", index=0)
        check(e.wait_event("item", since=m)["item"]["id"] == gq["items"][0]["id"], "changeToIndex")
        check(not e.request("changeToIndex", index=999)["ok"], "changeToIndex out of range")

        # pause / play / toggle / stop
        m = e.mark()
        e.ok("pause")
        e.wait_event("state", lambda x: x["state"] == "paused", since=m)
        e.drain(0.3)
        m = e.mark()
        e.drain(0.6)
        check(not e.evs("time", m), "time events while paused")
        m = e.mark()
        e.ok("play")
        e.wait_event("state", lambda x: x["state"] == "playing", since=m)
        m = e.mark()
        e.ok("toggle")
        e.wait_event("state", lambda x: x["state"] == "paused", since=m)
        m = e.mark()
        e.ok("toggle")
        e.wait_event("state", lambda x: x["state"] == "playing", since=m)

        m = e.mark()
        e.ok("seek", position=42.5)
        tm = e.wait_event("time", lambda x: x["position"] >= 42.5, since=m)
        check(tm["position"] < 44, "seek position %r" % tm["position"])
        m = e.mark()
        e.ok("volume", value=0.25)
        check(e.wait_event("volume", since=m)["value"] == 0.25, "volume event")

        # playNext / playLater
        search = e.ok("api", path="/v1/catalog/us/search", params={"term": "e", "types": "songs", "limit": 3})
        sids = [s["id"] for s in search["results"]["songs"]["data"]]
        before = e.ok("getQueue")
        e.ok("playNext", ids=[sids[0]])
        e.ok("playLater", ids=[sids[1], sids[2]])
        after = e.ok("getQueue")
        pos = after["position"]
        check(len(after["items"]) == len(before["items"]) + 3, "queue grew by 3")
        check(after["items"][pos + 1]["id"] == sids[0], "playNext inserted after current")
        check([x["id"] for x in after["items"][-2:]] == sids[1:3], "playLater appended")
        check(not e.request("playNext", ids=[])["ok"], "playNext empty ids")
        check(not e.request("playNext", ids=["nope"])["ok"], "playNext unknown id")

        e.ok("setRepeat", mode=2)
        check(not e.request("setRepeat", mode=7)["ok"], "setRepeat bad mode")
        e.ok("setRepeat", mode=0)
        e.ok("setAutoplay", on=True)
        e.ok("setAutoplay", on=False)
        order = [x["id"] for x in e.ok("getQueue")["items"]]
        e.ok("setShuffle", on=True)
        sh = e.ok("getQueue")
        check(sorted(x["id"] for x in sh["items"]) == sorted(order), "shuffle keeps same items")
        check(sh["items"][sh["position"]]["id"] == order[after["position"]], "shuffle keeps current")
        e.ok("setShuffle", on=False)
        check([x["id"] for x in e.ok("getQueue")["items"]] == order, "unshuffle restores order")

        m = e.mark()
        e.ok("stop")
        e.wait_event("state", lambda x: x["state"] == "stopped", since=m)

        # other queue kinds
        pl = e.ok("api", path="/v1/me/library/playlists")["data"][0]["id"]
        for kind, ids in (("song", [sids[0]]), ("songs", sids), ("playlist", [pl]),
                          ("playlist", ["pl.mock0000000001"]), ("station", ["ra.mock-1"]),
                          ("station", ["ra." + sids[0]]), ("album", [alb_id(e)])):
            m = e.mark()
            e.ok("setQueue", kind=kind, ids=ids, shuffle=False)
            e.wait_event("state", lambda x: x["state"] == "playing", since=m)
        check(not e.request("setQueue", kind="bogus", ids=["1"])["ok"], "bad kind")
        check(not e.request("setQueue", kind="album", ids=["0"])["ok"], "unknown album")
        check(not e.request("setQueue", kind="songs")["ok"], "missing ids")
        e.finish()
    finally:
        e.kill()


def alb_id(e):
    d = e.ok("api", path="/v1/catalog/us/search", params={"term": "a", "types": "albums", "limit": 1})
    return d["results"]["albums"]["data"][0]["id"]


def test_mock_auto_advance():
    e = mock_engine("--speed", "200")
    try:
        sids = [s["id"] for s in e.ok("api", path="/v1/catalog/us/search",
                                      params={"term": "e", "types": "songs", "limit": 2})["results"]["songs"]["data"]]
        m = e.mark()
        e.ok("setQueue", kind="songs", ids=sids)
        # each track is 150-300 s -> < 1.5 s at 200x
        e.wait_event("item", lambda x: x["item"] and x["item"]["id"] == sids[1], since=m, timeout=5)
        e.wait_event("state", lambda x: x["state"] == "completed", since=m, timeout=5)
        e.wait_event("item", lambda x: x["item"] is None, since=m, timeout=1)
        # repeat one keeps the same item
        m = e.mark()
        e.ok("setRepeat", mode=1)
        e.ok("setQueue", kind="song", ids=[sids[0]])
        e.drain(2.5)
        items = [x["item"] for x in e.evs("item", m)]
        check(items and all(i and i["id"] == sids[0] for i in items), "repeat one")
        check(not e.evs("state", m) or e.evs("state", m)[-1]["state"] == "playing", "repeat one keeps playing")
        # autoplay extends the queue at the end
        e.ok("setRepeat", mode=0)
        e.ok("setAutoplay", on=True)
        m = e.mark()
        e.ok("setQueue", kind="song", ids=[sids[1]])
        e.wait_event("queue", lambda x: x["length"] > 1, since=m, timeout=5)
        check(not [s for s in e.evs("state", m) if s["state"] == "completed"], "autoplay should not complete")
        e.finish()
    finally:
        e.kill()


def test_mock_protocol_errors():
    e = mock_engine()
    try:
        m = e.mark()
        e.send_raw("this is not json")
        check(e.wait_event("error", since=m)["fatal"] is False, "malformed -> non-fatal error")
        m = e.mark()
        e.send_raw(json.dumps({"cmd": "play"}))
        e.wait_event("error", lambda x: "id" in x["message"], since=m)
        r = e.request("frobnicate")
        check(not r["ok"] and "unknown" in r["error"], "unknown cmd")
        # ids are echoed exactly, even big / out-of-order ones
        for rid in (987654321, 5, 77):
            e.send_raw(json.dumps({"id": rid, "cmd": "getQueue"}))
        deadline = time.monotonic() + 5
        while not all(x in e.responses for x in (987654321, 5, 77)):
            check(time.monotonic() < deadline, "echoed ids missing")
            e._pump(0.2)
        e.finish()
    finally:
        e.kill()


def test_mock_quality():
    """[playback].quality -> ready.quality; setQuality validates and echoes; page gets the bitrate."""
    sys.path.insert(0, HERE)
    import importlib
    import tomllib

    eng = importlib.import_module("engine")
    for text, want in (("", "high"), ('[playback]\nquality = "standard"', "standard"),
                       ('[playback]\nquality = "HIGH"', "high"), ('[playback]\nquality = "lossless"', "high")):
        check(eng.playback_quality(tomllib.loads(text)) == want, "playback_quality(%r)" % text)
    page = eng.build_page_html("tok", "", "", None, "standard")
    check('"bitrate": 64' in page, "page config carries bitrate 64")
    check('"bitrate": 256' in eng.build_page_html("tok", "", "", None), "default bitrate 256")

    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        path = os.path.join(tmp, "config.toml")
        with open(path, "w") as f:
            f.write('[playback]\nquality = "standard"\n')
        e = mock_engine("--config", path)
        try:
            check(e.evs("ready")[0].get("quality") == "standard", "ready.quality from config")
            check(e.ok("setQuality", quality="high") == {"quality": "high"}, "setQuality high echoed")
            check(e.ok("setQuality", quality="standard") == {"quality": "standard"}, "setQuality standard echoed")
            r = e.request("setQuality", quality="lossless")
            check(not r["ok"] and "quality" in r["error"], "unsupported quality rejected")
            check(not e.request("setQuality")["ok"], "missing quality rejected")
            e.finish()
        finally:
            e.kill()
        e = mock_engine("--config", os.path.join(tmp, "missing.toml"))
        try:
            check(e.evs("ready")[0].get("quality") == "high", "ready.quality defaults to high")
            e.finish()
        finally:
            e.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def _import_engine():
    sys.path.insert(0, HERE)
    import importlib

    return importlib.import_module("engine")


def test_crossfade_config():
    """[playback].crossfade parsing: missing/invalid -> 6, clamped to 0..12."""
    import tomllib

    eng = _import_engine()
    for text, want in (("", 6.0), ("[playback]\ncrossfade = 0", 0.0), ("[playback]\ncrossfade = 2.5", 2.5),
                       ("[playback]\ncrossfade = 4", 4.0), ("[playback]\ncrossfade = 99", 12.0),
                       ("[playback]\ncrossfade = -3", 0.0), ('[playback]\ncrossfade = "8"', 6.0),
                       ("[playback]\ncrossfade = true", 6.0), ("[playback]\ncrossfade = nan", 6.0),
                       ("[playback]\ncrossfade = inf", 6.0)):
        got = eng.playback_crossfade(tomllib.loads(text))
        check(got == want and isinstance(got, float), "playback_crossfade(%r) = %r" % (text, got))
    check('"crossfade": 3.5' in eng.build_page_html("tok", "", "", None, "high", 3.5), "page config carries crossfade")
    check('"crossfade": 6.0' in eng.build_page_html("tok", "", "", None), "page default crossfade 6")


def test_mock_crossfade_unit():
    """MockPlayer fade rules, driven tick by tick (in-process, events captured)."""
    import io
    import math

    eng = _import_engine()
    old = eng._proto
    eng._proto = io.StringIO()
    try:
        lib = eng.MockLibrary("us")
        p = eng.MockPlayer(lib, rng_seed=1)
        evs = lambda: [json.loads(x) for x in eng._proto.getvalue().splitlines()]
        sids = list(lib.songs)[:3]
        p.cmd_volume({"value": 0.5})
        p.cmd_setQueue({"kind": "songs", "ids": sids})
        check(p.crossfade == 6.0, "default crossfade")
        eng._proto.truncate(0)
        eng._proto.seek(0)

        def run(secs, step=0.05):
            for _ in range(int(round(secs / step))):
                p.tick(step)

        d = p.dur()
        run(d - 10)
        check(abs(p.effective_volume() - 0.5) < 1e-9, "full volume before the fade window")
        run(7)  # 3 s left: half way through the 6 s fade-out
        v = p.effective_volume()
        check(0.1 < v < 0.45 and p.volume == 0.5, "fading out: effective %.3f, base %.3f" % (v, p.volume))
        # seek back out of the window restores the volume; seeking into it starts a fresh fade from 1
        p.cmd_seek({"position": 20})
        check(p.effective_volume() == 0.5, "seek back restores volume")
        p.cmd_seek({"position": d - 4})
        check(p.effective_volume() == 0.5, "seek into the window starts at full volume")
        run(2)
        check(p.effective_volume() < 0.45, "then fades over what is left")
        # pause during the fade -> base volume
        p.cmd_pause({})
        check(p.effective_volume() == 0.5, "pause restores volume")
        p.cmd_play({})
        run(2.2)  # into the next item (natural advance)
        check(p.pos == 1, "advanced to the next item")
        check(p.fade_in and p.effective_volume() < 0.5, "fade-in after a natural advance")
        run(1.0)
        mid = p.effective_volume()
        run(2.5)  # fade-in is min(6, 3) = 3 s long
        check(0 < mid < 0.5 and p.effective_volume() == 0.5 and not p.fade_in, "fade-in completes (mid %.3f)" % mid)
        # user skip while fading out: no fade-in on the next item
        p.cmd_seek({"position": p.dur() - 2})
        run(1)
        check(p.effective_volume() < 0.5, "fading again")
        p.cmd_next({})
        check(p.pos == 2 and p.effective_volume() == 0.5 and not p.fade_in, "skip: next item at full volume")
        # repeat one: no fade-out
        p.cmd_setRepeat({"mode": 1})
        p.cmd_seek({"position": p.dur() - 3})
        run(2)
        check(p.effective_volume() == 0.5, "repeat one does not fade")
        p.cmd_setRepeat({"mode": 0})
        # disabled
        check(p.cmd_setCrossfade({"seconds": 0}) == {"seconds": 0.0}, "setCrossfade 0")
        p.cmd_seek({"position": p.dur() - 3})
        run(2)
        check(p.effective_volume() == 0.5, "crossfade 0 does not fade")
        check(p.cmd_setCrossfade({"seconds": 30}) == {"seconds": 12.0}, "setCrossfade clamps to 12")
        check(p.cmd_setCrossfade({"seconds": -1}) == {"seconds": 0.0}, "setCrossfade clamps to 0")
        for bad in ("5", None, True, float("nan")):
            try:
                p.cmd_setCrossfade({"seconds": bad})
                raise Fail("setCrossfade accepted %r" % (bad,))
            except eng.ApiError:
                pass
        check(not [e for e in evs() if e.get("event") == "volume"], "fading emitted volume events")
        check(math.isclose(p.volume, 0.5), "base volume untouched")
    finally:
        eng._proto = old


def test_mock_crossfade():
    """ready.crossfade from config, setCrossfade over the protocol, no volume events while fading."""
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        path = os.path.join(tmp, "config.toml")
        with open(path, "w") as f:
            f.write("[playback]\ncrossfade = 2.5\n")
        e = mock_engine("--config", path, "--speed", "100")
        try:
            check(e.evs("ready")[0].get("crossfade") == 2.5, "ready.crossfade from config")
            check(e.ok("setCrossfade", seconds=4) == {"seconds": 4.0}, "setCrossfade echoes")
            check(e.ok("setCrossfade", seconds=40) == {"seconds": 12.0}, "setCrossfade clamps")
            r = e.request("setCrossfade", seconds="4")
            check(not r["ok"] and "seconds" in r["error"], "setCrossfade rejects non-numbers")
            check(not e.request("setCrossfade")["ok"], "setCrossfade without seconds")
            e.ok("volume", value=0.4)
            sids = [s["id"] for s in e.ok("api", path="/v1/catalog/us/search",
                                          params={"term": "e", "types": "songs", "limit": 2})["results"]["songs"]["data"]]
            e.drain(0.2)
            m = e.mark()
            e.ok("setQueue", kind="songs", ids=sids)
            e.wait_event("item", lambda x: x["item"] and x["item"]["id"] == sids[1], since=m, timeout=10)
            e.wait_event("state", lambda x: x["state"] == "completed", since=m, timeout=10)
            check(not e.evs("volume", m), "volume events while crossfading: %r" % e.evs("volume", m))
            e.finish()
        finally:
            e.kill()
        for text, want in (("", 6.0), ("[playback]\ncrossfade = 0\n", 0.0), ('[playback]\ncrossfade = "x"\n', 6.0)):
            with open(path, "w") as f:
                f.write(text)
            e = mock_engine("--config", path)
            try:
                check(e.evs("ready")[0].get("crossfade") == want, "ready.crossfade for %r" % text)
                e.finish()
            finally:
                e.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def test_mock_browse_api():
    """Charts, genres, Apple-curated playlists, album ids on queue items (mock)."""
    e = mock_engine()
    try:
        sf = "{{storefrontId}}"
        g = e.ok("api", path="/v1/catalog/%s/genres" % sf)["data"]
        byid = {x["id"]: x for x in g}
        check(all(x["type"] == "genres" and x["attributes"]["name"] for x in g), "genre shape")
        check(byid["34"]["attributes"]["name"] == "Music" and byid["14"]["attributes"]["parentId"] == "34", "genre tree")
        names = {x["attributes"]["name"] for x in g}
        for s in e.ok("api", path="/v1/me/library/songs", params={"limit": 100})["data"]:
            check(set(s["attributes"]["genreNames"]) <= names, "genre missing from /genres: %r"
                  % s["attributes"]["genreNames"])
        check(e.ok("api", path="/v1/catalog/us/genres/20")["data"][0]["attributes"]["name"] == "Alternative",
              "single genre")

        ch = e.ok("api", path="/v1/catalog/%s/charts" % sf, params={"types": "songs,albums,playlists", "limit": 5})
        for t, name in (("songs", "Top Songs"), ("albums", "Top Albums"), ("playlists", "Top Playlists")):
            lst = ch["results"][t]
            check(isinstance(lst, list) and lst, "charts.%s is a list of charts" % t)
            c = lst[0]
            check(c["chart"] == "most-played" and c["name"] == name and c["href"].startswith("/v1/catalog/us/charts?"),
                  "chart object %s: %r" % (t, {k: c[k] for k in c if k != "data"}))
            check(1 <= len(c["data"]) <= 5 and all(x["type"] == t for x in c["data"]), "chart data %s" % t)
        nxt = ch["results"]["songs"][0]["next"]
        page2 = e.ok("api", path=nxt)["results"]["songs"][0]["data"]
        check(page2 and page2[0]["id"] not in {x["id"] for x in ch["results"]["songs"][0]["data"]}, "chart next page")
        alt = e.ok("api", path="/v1/catalog/us/charts", params={"types": "songs", "genre": "20", "limit": 50})
        alt_songs = alt["results"]["songs"][0]["data"]
        check(alt_songs and all({"Alternative", "Indie Rock", "Shoegaze"} & set(x["attributes"]["genreNames"])
                                for x in alt_songs), "genre-filtered chart")
        check(set(alt["results"]) == {"songs"}, "only requested types")
        check(not e.request("api", path="/v1/catalog/us/charts", params={})["ok"], "charts without types")

        pls = ch["results"]["playlists"][0]["data"]
        ed = e.ok("api", path="/v1/catalog/us/charts", params={"types": "playlists", "limit": 50})
        ed = ed["results"]["playlists"][0]["data"]
        check(len(ed) >= 8, "at least 8 editorial playlists, got %d" % len(ed))
        for pl in ed:
            a = pl["attributes"]
            check(a["curatorName"] == "Apple Music" and a["playlistType"] == "editorial", "curated: %r" % a["name"])
            check(a["description"]["short"] and "{w}x{h}" in a["artwork"]["url"], "description/artwork %r" % a["name"])
            full = e.ok("api", path="/v1/catalog/%s/playlists/%s" % (sf, pl["id"]), params={"include": "tracks"})
            tr = full["data"][0]["relationships"]["tracks"]["data"]
            check(tr and tr[0]["type"] == "songs", "playlist %s tracks" % pl["id"])
        byids = e.ok("api", path="/v1/catalog/us/playlists", params={"ids": ",".join(x["id"] for x in pls[:3])})
        check([x["id"] for x in byids["data"]] == [x["id"] for x in pls[:3]], "playlists?ids=")

        lp = e.ok("api", path="/v1/me/library/playlists")["data"]
        check(len(lp) >= 4 and all(x["type"] == "library-playlists" for x in lp), "library playlists still work")

        # queue items (library album -> i.xxx songs) carry a catalog albumId the album endpoint knows
        lib_alb = e.ok("api", path="/v1/me/library/albums")["data"][0]["id"]
        e.ok("setQueue", kind="album", ids=[lib_alb])
        libsongs = e.ok("api", path="/v1/me/library/songs", params={"limit": 3})["data"]
        e.ok("playNext", ids=[x["id"] for x in libsongs])
        for it in e.ok("getQueue")["items"]:
            check(it.get("albumId") and not it["albumId"].startswith("l."), "catalog albumId on %r" % it["id"])
            alb = e.ok("api", path="/v1/catalog/%s/albums/%s" % (sf, it["albumId"]))
            check(alb["data"][0]["id"] == it["albumId"], "album %s resolves" % it["albumId"])
        e.finish()
    finally:
        e.kill()


def test_mock_queue_edit():
    """removeFromQueue / moveInQueue / clearQueue: upcoming items only, `queue` event after each."""
    e = mock_engine()
    try:
        alb = alb_id(e)
        e.ok("setQueue", kind="album", ids=[alb], startIndex=2, shuffle=False)
        q = e.ok("getQueue")
        ids = [x["id"] for x in q["items"]]
        check(q["position"] == 2 and len(ids) >= 6, "queue %r" % q)
        cur = ids[2]
        # remove an upcoming item
        m = e.mark()
        check(e.ok("removeFromQueue", index=4) == {}, "removeFromQueue data")
        ev = e.wait_event("queue", since=m)
        check(ev == {"event": "queue", "position": 2, "length": len(ids) - 1}, "queue event after remove: %r" % ev)
        exp = ids[:4] + ids[5:]
        check([x["id"] for x in e.ok("getQueue")["items"]] == exp, "item removed")
        # remove a played item: the position follows the current item
        m = e.mark()
        e.ok("removeFromQueue", index=0)
        check(e.wait_event("queue", since=m)["position"] == 1, "position after removing a played item")
        exp = exp[1:]
        q = e.ok("getQueue")
        check([x["id"] for x in q["items"]] == exp and q["items"][q["position"]]["id"] == cur, "current kept")
        for bad in ({"index": 1}, {"index": 99}, {"index": -1}, {"index": "2"}, {}):
            r = e.request("removeFromQueue", **bad)
            check(not r["ok"], "removeFromQueue %r must fail" % bad)
        # move: last upcoming item to right after the current one
        last = len(exp) - 1
        m = e.mark()
        check(e.ok("moveInQueue", **{"from": last, "to": 2}) == {}, "moveInQueue data")
        e.wait_event("queue", since=m)
        exp = exp[:2] + [exp[last]] + exp[2:last]
        check([x["id"] for x in e.ok("getQueue")["items"]] == exp, "moved: %r" % exp)
        e.ok("moveInQueue", **{"from": 2, "to": 3})
        exp[2], exp[3] = exp[3], exp[2]
        check([x["id"] for x in e.ok("getQueue")["items"]] == exp, "moved down")
        for bad in ({"from": 1, "to": 3}, {"from": 3, "to": 1}, {"from": 0, "to": 3}, {"from": 3, "to": 0},
                    {"from": 3, "to": 99}, {"from": 3}, {"from": True, "to": 3}):
            check(not e.request("moveInQueue", **bad)["ok"], "moveInQueue %r must fail" % bad)
        # next follows the new order
        m = e.mark()
        e.ok("next")
        check(e.wait_event("item", since=m)["item"]["id"] == exp[2], "next follows the edited order")
        # clearQueue keeps the current item (and what was played)
        m = e.mark()
        check(e.ok("clearQueue") == {}, "clearQueue data")
        ev = e.wait_event("queue", since=m)
        check(ev["position"] == 2 and ev["length"] == 3, "queue event after clear: %r" % ev)
        check([x["id"] for x in e.ok("getQueue")["items"]] == exp[:3], "cleared upcoming")
        e.ok("clearQueue")  # nothing left to clear: still ok
        # unshuffle after editing a shuffled queue keeps the edit
        e.ok("setQueue", kind="album", ids=[alb], shuffle=True)
        q = e.ok("getQueue")
        gone = q["items"][1]["id"]
        e.ok("removeFromQueue", index=1)
        e.ok("setShuffle", on=False)
        q2 = [x["id"] for x in e.ok("getQueue")["items"]]
        check(gone not in q2 and len(q2) == len(q["items"]) - 1, "removed item stays removed after unshuffle")
        e.ok("setShuffle", on=False)
        e.finish()
    finally:
        e.kill()


def test_mock_station_and_resume():
    """startStation for every kind, setQueue startTime / paused (session resume)."""
    e = mock_engine()
    try:
        song = e.ok("api", path="/v1/catalog/us/search", params={"term": "a", "types": "songs", "limit": 1})
        song = song["results"]["songs"]["data"][0]
        sid = song["id"]
        art = song["relationships"]["artists"]["data"][0]["id"]
        for kind, sid_ in (("song", sid), ("song", "i." + sid), ("artist", art), ("album", alb_id(e)),
                           ("album", e.ok("api", path="/v1/me/library/albums")["data"][0]["id"]),
                           ("playlist", "pl.mock0000000002"), ("playlist", "p.Mock0001")):
            m = e.mark()
            check(e.ok("startStation", kind=kind, ids=[sid_]) == {}, "startStation %s data" % kind)
            e.wait_event("state", lambda x: x["state"] == "playing", since=m)
            q = e.ok("getQueue")
            check(q["position"] == 0 and len(q["items"]) == 10, "station queue for %s: %d" % (kind, len(q["items"])))
            if kind == "song":
                check(q["items"][0]["id"] == sid, "song station starts with the seed")
            if kind == "artist":
                check(q["items"][0]["artistId"] == art, "artist station starts with the artist")
        e.ok("startStation", kind="song", itemId=sid)
        for bad in ({"kind": "song"}, {"kind": "song", "ids": ["nope"]}, {"kind": "genre", "ids": [sid]},
                    {"kind": "artist", "ids": ["0"]}, {"kind": "album", "ids": ["0"]},
                    {"kind": "playlist", "ids": ["pl.nope"]}):
            check(not e.request("startStation", **bad)["ok"], "startStation %r must fail" % bad)
        rec = e.ok("api", path="/v1/me/recent/played")["data"]
        check(rec[0]["type"] == "stations" and rec[0]["id"] == "ra." + sid, "station in recently played: %r"
              % [(x["type"], x["id"]) for x in rec[:3]])

        # resume: prepared, paused, at startTime
        alb = alb_id(e)
        m = e.mark()
        check(e.ok("setQueue", kind="album", ids=[alb], startIndex=1, startTime=30.5, paused=True) == {}, "paused data")
        e.drain(0.6)
        it = e.wait_event("item", since=m)["item"]
        tm = e.evs("time", m)
        check(tm and all(abs(x["position"] - 30.5) < 0.01 for x in tm), "time held at startTime: %r" % tm)
        sts = [x["state"] for x in e.evs("state", m)]
        check(sts and sts[-1] == "paused" and "playing" not in sts, "prepared state: %r" % sts)
        q = e.ok("getQueue")
        check(q["position"] == 1 and q["items"][1]["id"] == it["id"], "prepared queue position")
        m = e.mark()
        e.ok("seek", position=40)
        check(abs(e.wait_event("time", since=m)["position"] - 40) < 0.01, "seek while prepared")
        m = e.mark()
        e.ok("play")
        e.wait_event("state", lambda x: x["state"] == "playing", since=m)
        e.drain(0.6)
        tms = e.evs("time", m)
        check(tms and 40 <= tms[-1]["position"] < 42, "plays on from the start time: %r" % tms[-1:])
        check(not e.evs("item", m), "no item change on play")
        # startTime without paused: plays from there
        m = e.mark()
        e.ok("setQueue", kind="album", ids=[alb], startTime=12)
        e.wait_event("state", lambda x: x["state"] == "playing", since=m)
        check(e.wait_event("time", since=m)["position"] >= 12, "startTime applied")
        for bad in ({"startTime": -1}, {"startTime": "5"}, {"startTime": True}):
            check(not e.request("setQueue", kind="album", ids=[alb], **bad)["ok"], "setQueue %r must fail" % bad)
        e.finish()
    finally:
        e.kill()


def test_mock_artist_api():
    """Artist page: views=… on the artist, /view/<name>, include, editorialNotes."""
    e = mock_engine()
    try:
        sf = "{{storefrontId}}"
        arid = "1600000004"
        d = e.ok("api", path="/v1/catalog/%s/artists/%s" % (sf, arid),
                 params={"views": "top-songs,full-albums,singles,similar-artists,latest-release",
                         "include": "albums,station", "limit[views]": 20})
        a = d["data"][0]
        at = a["attributes"]
        check(at["name"] == "Night Arcade" and at["genreNames"] and "{w}x{h}" in at["artwork"]["url"], "artist attrs")
        check(at["editorialNotes"]["short"], "artist editorialNotes.short")
        views = a["views"]
        check(set(views) == {"top-songs", "full-albums", "singles", "similar-artists", "latest-release"}, "views")
        for name, title in (("top-songs", "Top Songs"), ("full-albums", "Albums"), ("singles", "Singles & EPs"),
                            ("similar-artists", "Similar Artists"), ("latest-release", "Latest Release")):
            v = views[name]
            check(v["attributes"]["title"] == title and v["data"], "view %s: %r" % (name, v.get("attributes")))
            check(v["href"] == "/v1/catalog/us/artists/%s/view/%s" % (arid, name), "view href %s" % name)
        check(all(x["type"] == "songs" and x["attributes"]["artistName"] == "Night Arcade"
                  for x in views["top-songs"]["data"]), "top songs by the artist")
        check(all(not x["attributes"]["isSingle"] for x in views["full-albums"]["data"]), "full albums")
        check(all(x["attributes"]["isSingle"] for x in views["singles"]["data"]), "singles")
        check(len(views["latest-release"]["data"]) == 1, "one latest release")
        latest = views["latest-release"]["data"][0]["attributes"]["releaseDate"]
        allrel = [x["attributes"]["releaseDate"] for x in views["full-albums"]["data"] + views["singles"]["data"]]
        check(latest == max(allrel), "latest release is the newest")
        check(all(x["type"] == "artists" and x["id"] != arid for x in views["similar-artists"]["data"]), "similar")
        alb_rel = a["relationships"]["albums"]["data"]
        check(alb_rel and "attributes" in alb_rel[0], "include=albums gives full resources")
        st = a["relationships"]["station"]["data"][0]
        check(st["id"] == "ra." + arid and st["type"] == "stations", "include=station")
        m = e.mark()
        e.ok("setQueue", kind="station", ids=[st["id"]])
        e.wait_event("state", lambda x: x["state"] == "playing", since=m)
        # the separate view endpoints (top-songs kept working)
        for name in ("top-songs", "full-albums", "singles", "similar-artists", "latest-release"):
            v = e.ok("api", path="/v1/catalog/%s/artists/%s/view/%s" % (sf, arid, name))
            check(v["data"] and v["attributes"]["title"] and v["href"].endswith("/view/" + name), "view path %s" % name)
        top = e.ok("api", path="/v1/catalog/us/artists/%s/view/top-songs" % arid, params={"limit": 2})
        check(len(top["data"]) == 2 and "next" in top, "view paging")
        check(not e.request("api", path="/v1/catalog/us/artists/%s/view/bogus" % arid)["ok"], "unknown view 404")
        check(not e.request("api", path="/v1/catalog/us/artists/%s" % arid, params={"views": "bogus"})["ok"],
              "unknown views= 400")
        plain = e.ok("api", path="/v1/catalog/us/artists/%s" % arid)["data"][0]
        check("views" not in plain, "no views unless asked")
        e.finish()
    finally:
        e.kill()


def test_mock_library_writes_ratings():
    """POST /v1/me/library, playlist create / add tracks, ratings GET/PUT/DELETE, method/body checks."""
    e = mock_engine()
    try:
        owned = {x["attributes"]["playParams"]["catalogId"]
                 for x in e.ok("api", path="/v1/me/library/songs", params={"limit": 100})["data"]}
        owned |= {x["attributes"]["playParams"]["catalogId"]
                  for x in e.ok("api", path="/v1/me/library/songs", params={"limit": 100, "offset": 100})["data"]}
        allsongs = e.ok("api", path="/v1/catalog/us/charts", params={"types": "songs", "limit": 200})
        allsongs = [x["id"] for x in allsongs["results"]["songs"][0]["data"]]
        new = [x for x in allsongs if x not in owned][:2]
        check(len(new) == 2, "need songs outside the library")
        r = e.ok("api", method="POST", path="/v1/me/library", params={"ids[songs]": ",".join(new)})
        check(r == {}, "library add -> {} (202): %r" % r)
        lib = e.ok("api", path="/v1/me/library/songs", params={"limit": 100})
        lib = lib["data"] + e.ok("api", path="/v1/me/library/songs", params={"limit": 100, "offset": 100})["data"]
        check({"i." + x for x in new} <= {x["id"] for x in lib}, "added songs listed")
        alb = alb_id(e)
        e.ok("api", method="POST", path="/v1/me/library", params={"ids[albums]": alb})
        check("l." + alb in {x["id"] for x in e.ok("api", path="/v1/me/library/albums", params={"limit": 100})["data"]},
              "added album listed")
        ra = e.ok("api", path="/v1/me/library/recently-added")["data"]
        check(ra[0]["id"] == "l." + alb, "recently added starts with the album: %r" % ra[0]["id"])
        e.ok("api", method="POST", path="/v1/me/library", params={"ids[playlists]": "pl.mock0000000003"})
        lp = e.ok("api", path="/v1/me/library/playlists")["data"]
        check(any(x["attributes"]["name"] == "Chill Electronic" and x["attributes"]["hasCatalog"] for x in lp),
              "added playlist listed")
        for bad in ({}, {"ids[songs]": "nope"}):
            check(not e.request("api", method="POST", path="/v1/me/library", params=bad)["ok"], "bad add %r" % bad)
        # create a playlist, add tracks
        body = {"attributes": {"name": "Road Trip", "description": "for the car"},
                "relationships": {"tracks": {"data": [{"id": new[0], "type": "songs"}]}}}
        c = e.ok("api", method="POST", path="/v1/me/library/playlists", body=body)
        pl = c["data"][0]
        check(pl["type"] == "library-playlists" and pl["id"].startswith("p.") and pl["attributes"]["name"] == "Road Trip",
              "created playlist: %r" % pl)
        check(pl["attributes"]["description"]["standard"] == "for the car", "description")
        r = e.ok("api", method="POST", path="/v1/me/library/playlists/%s/tracks" % pl["id"],
                 body={"data": [{"id": new[1], "type": "songs"}, {"id": "i." + new[0], "type": "library-songs"}]})
        check(r == {}, "add tracks -> {} (204)")
        tr = e.ok("api", path="/v1/me/library/playlists/%s/tracks" % pl["id"])["data"]
        check([x["id"] for x in tr] == ["i." + new[0], "i." + new[1], "i." + new[0]], "playlist tracks: %r" % tr)
        check(pl["id"] in {x["id"] for x in e.ok("api", path="/v1/me/library/playlists")["data"]}, "listed")
        m = e.mark()
        e.ok("setQueue", kind="playlist", ids=[pl["id"]])
        e.wait_event("state", lambda x: x["state"] == "playing", since=m)
        for path, b in (("/v1/me/library/playlists", {"attributes": {}}),
                        ("/v1/me/library/playlists/p.nope/tracks", {"data": [{"id": new[0], "type": "songs"}]}),
                        ("/v1/me/library/playlists/%s/tracks" % pl["id"], {"data": "x"})):
            check(not e.request("api", method="POST", path=path, body=b)["ok"], "bad POST %s" % path)
        # ratings
        for ty, rid in (("songs", new[0]), ("albums", alb), ("playlists", "pl.mock0000000001"),
                        ("library-songs", "i." + new[0])):
            path = "/v1/me/ratings/%s/%s" % (ty, rid)
            r = e.request("api", path=path)
            check(not r["ok"] and "404" in r["error"], "unrated -> 404: %r" % r)
            put = e.ok("api", method="PUT", path=path, body={"type": "rating", "attributes": {"value": 1}})
            check(put["data"][0]["attributes"]["value"] == 1 and put["data"][0]["type"] == "ratings", "PUT rating")
            check(e.ok("api", path=path)["data"][0]["attributes"]["value"] == 1, "GET love")
            e.ok("api", method="PUT", path=path, body={"type": "rating", "attributes": {"value": -1}})
            check(e.ok("api", path=path)["data"][0]["attributes"]["value"] == -1, "GET dislike")
            check(e.ok("api", method="DELETE", path=path) == {}, "DELETE -> {}")
            check(not e.request("api", path=path)["ok"], "deleted rating -> 404")
        for b in ({"type": "rating", "attributes": {"value": 2}}, {"attributes": {"value": 1}}, None):
            check(not e.request("api", method="PUT", path="/v1/me/ratings/songs/%s" % new[0], body=b)["ok"],
                  "bad rating body %r" % b)
        check(not e.request("api", method="PUT", path="/v1/me/ratings/songs/nope",
                            body={"type": "rating", "attributes": {"value": 1}})["ok"], "rate unknown song")
        check(not e.request("api", method="PATCH", path="/v1/me/library")["ok"], "bad method")
        check(not e.request("api", method="POST", path="/v1/me/library/playlists", body=[1])["ok"], "array body")
        check(not e.request("api", method="POST", path="/v1/catalog/us/songs")["ok"], "POST to catalog")
        check(e.ok("api", method="GET", path="/v1/catalog/us/songs/%s" % new[0])["data"], "explicit GET")
        e.finish()
    finally:
        e.kill()
    u = Engine(["--mock", "--unauthorized"])
    try:
        u.wait_event("ready")
        r = u.request("api", method="PUT", path="/v1/me/ratings/songs/1800000001",
                      body={"type": "rating", "attributes": {"value": 1}})
        check(not r["ok"] and "401" in r["error"], "ratings need auth")
        u.finish()
    finally:
        u.kill()


def test_mock_search_radio_foryou():
    """Search with=topResults, suggestions, radio stations/genres, recent/played, recommendations."""
    e = mock_engine()
    try:
        sf = "{{storefrontId}}"
        d = e.ok("api", path="/v1/catalog/%s/search" % sf,
                 params={"term": "night", "types": "songs,albums,artists,playlists", "with": "topResults"})
        top = d["results"]["top"]["data"]
        check(top and top[0]["type"] == "artists" and top[0]["attributes"]["name"] == "Night Arcade",
              "top results start with the artist: %r" % [x["type"] for x in top])
        check(len({x["type"] for x in top}) >= 2, "top results are mixed")
        check(d["meta"]["results"]["order"][0] == "top", "order has top first")
        check("top" not in e.ok("api", path="/v1/catalog/us/search", params={"term": "night"})["results"],
              "no top without with=topResults")
        sg = e.ok("api", path="/v1/catalog/%s/search/suggestions" % sf,
                  params={"term": "ni", "kinds": "terms,topResults", "types": "songs,artists,albums"})
        sug = sg["results"]["suggestions"]
        terms = [x for x in sug if x["kind"] == "terms"]
        tops = [x for x in sug if x["kind"] == "topResults"]
        check(terms and all("ni" in x["searchTerm"] and x["displayTerm"] for x in terms), "term suggestions %r" % terms)
        check(tops and all(x["content"]["type"] in ("songs", "artists", "albums") for x in tops), "top suggestions")
        only = e.ok("api", path="/v1/catalog/us/search/suggestions", params={"term": "ni", "kinds": "terms"})
        check(all(x["kind"] == "terms" for x in only["results"]["suggestions"]), "kinds=terms only")
        check(not e.request("api", path="/v1/catalog/us/search/suggestions", params={})["ok"], "suggestions w/o term")

        live = e.ok("api", path="/v1/catalog/%s/stations" % sf, params={"filter[featured]": "apple-music-live-radio"})
        check(2 <= len(live["data"]) <= 3 and all(x["attributes"]["isLive"] for x in live["data"]), "live radio")
        for x in live["data"]:
            a = x["attributes"]
            check(x["id"].startswith("ra.") and a["name"] and "{w}x{h}" in a["artwork"]["url"]
                  and a["editorialNotes"]["short"], "live station shape %r" % x["id"])
        mine = e.ok("api", path="/v1/catalog/us/stations", params={"filter[identity]": "personal"})["data"]
        check(len(mine) == 1 and mine[0]["id"].startswith("ra."), "personal station")
        gs = e.ok("api", path="/v1/catalog/%s/station-genres" % sf)["data"]
        check(len(gs) >= 3 and all(x["type"] == "station-genres" and x["attributes"]["name"] for x in gs), "genres")
        gst = e.ok("api", path="/v1/catalog/us/station-genres/%s/stations" % gs[0]["id"])["data"]
        check(len(gst) >= 2 and all(x["type"] == "stations" for x in gst), "genre stations")
        check(e.ok("api", path="/v1/catalog/us/stations/%s" % gst[0]["id"])["data"][0]["id"] == gst[0]["id"], "station")
        check(not e.request("api", path="/v1/catalog/us/station-genres/0/stations")["ok"], "unknown station genre")
        check(not e.request("api", path="/v1/catalog/us/stations")["ok"], "stations needs a filter")
        for st in (live["data"][0], mine[0], gst[0]):
            m = e.mark()
            e.ok("setQueue", kind="station", ids=[st["id"]])
            e.wait_event("state", lambda x: x["state"] == "playing", since=m)
            check(len(e.ok("getQueue")["items"]) == 10, "station %s queue" % st["id"])

        rp = e.ok("api", path="/v1/me/recent/played")
        check(rp["data"][0]["id"] == gst[0]["id"], "recently played: last station first")
        check({x["type"] for x in rp["data"]} >= {"albums", "playlists", "stations"}, "recent containers mixed")
        recs = e.ok("api", path="/v1/me/recommendations")["data"]
        titles = [x["attributes"]["title"]["stringForDisplay"] for x in recs]
        check(titles[0] == "Made for You" and len(recs) >= 4, "recommendation rows: %r" % titles)
        mfy = recs[0]["relationships"]["contents"]["data"]
        check(len(mfy) >= 4 and all(x["attributes"]["playlistType"] == "personal-mix" for x in mfy), "personal mixes")
        for r in recs:
            check(r["relationships"]["contents"]["data"], "row %r empty" % r["attributes"]["title"])
        e.finish()
    finally:
        e.kill()


def test_mock_eof_exits():
    e = mock_engine()
    try:
        e.p.stdin.close()
        rc = e.p.wait(timeout=5)
        check(rc == 0, "EOF exit code %s" % rc)
        e.assert_clean()
    finally:
        e.kill()


# ---------------------------------------------------------------------------
# real QtWebEngine tests
# ---------------------------------------------------------------------------

def sandbox_env(tmp, config_text=None):
    home = os.path.join(tmp, "home")
    cfg = os.path.join(tmp, "config")
    os.makedirs(os.path.join(cfg, "amlite"), exist_ok=True)
    os.makedirs(home, exist_ok=True)
    if config_text is not None:
        with open(os.path.join(cfg, "amlite", "config.toml"), "w") as f:
            f.write(config_text)
    env = dict(os.environ)
    env.update(HOME=home, XDG_CONFIG_HOME=cfg, XDG_DATA_HOME=os.path.join(tmp, "data"),
               XDG_CACHE_HOME=os.path.join(tmp, "cache"), QT_QPA_PLATFORM="offscreen")
    env.pop("QTWEBENGINE_CHROMIUM_FLAGS", None)
    env.pop("AMLITE_DEBUG", None)
    return env


def test_real_no_token():
    """No token configured: engine waits signed-out (no Qt), reports needsToken."""
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        env = sandbox_env(tmp)
        cfgdir = os.path.join(env["XDG_CONFIG_HOME"], "amlite")
        os.makedirs(cfgdir, exist_ok=True)
        with open(os.path.join(cfgdir, "config.toml"), "w") as f:
            f.write("[apple]\nallow_web_token = false\n")  # never touch the network in tests
        e = Engine([], env=env)
        try:
            rd = e.wait_event("ready", timeout=20)
            check(rd.get("needsToken") is True and rd.get("authorized") is False, "needsToken ready: %r" % rd)
            check(rd.get("webTokenAllowed") is False, "webTokenAllowed honours config")
            r = e.request("api", path="/v1/me/library/songs")
            check(not r["ok"] and "signed out" in r["error"], "requests rejected while signed out: %r" % r)
            r = e.request("fetchToken")
            check(not r["ok"] and "disabled" in r["error"], "fetchToken disabled by config: %r" % r)
            check(not os.path.exists(os.path.join(tmp, "home", ".config", "amlite")), "touched real config")
            e.finish(timeout=10)
        finally:
            e.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# A tiny stand-in for musickit.js: one queue of fake 8 s songs, time driven by a timer,
# and volume handled the way MusicKit v3 does it (music.volume reads/writes the <audio>
# element, element `volumechange` -> playbackVolumeDidChange, the user's volume is
# re-applied to the player when an item starts). Lets the real page JS (crossfade) run
# in QtWebEngine without a token, network or DRM. The queue mirrors the v3 Queue internals
# the engine relies on (_queueItems of {item, isAutoplay}, _itemIDs, _position,
# spliceQueueItems, _mediaItemPlayback.playOptions, setQueue({startPlaying, startWith}),
# play() starting queue.position, setStationQueue, services.itemLoader.createAutoplayStation).
STUB_MUSICKIT = r"""
(function () {
  const L = {};
  const PS = {none: 0, loading: 1, playing: 2, paused: 3, stopped: 4, ended: 5, seeking: 6, waiting: 8, completed: 10};
  const DUR = 8;
  let audio = null;
  const inst = {
    isAuthorized: false, storefrontId: 'us', bitrate: 256, repeatMode: 0, shuffleMode: 0, autoplayEnabled: false,
    playbackState: 0, currentPlaybackTime: 0, currentPlaybackDuration: 0, nowPlayingItem: null,
    queue: {
      _queueItems: [], _itemIDs: [], _position: -1,
      get items() { return this._queueItems.map((q) => q.item); },
      get length() { return this._queueItems.length; },
      get position() { return this._position; },
      set position(v) { this._position = v; inst._emit('queuePositionDidChange'); },
      item(i) { const q = this._queueItems[i]; return q && q.item; },
      get nextPlayableItem() { return this.item(this._position + 1); },
      spliceQueueItems(start, n, add) {
        add = add || [];
        const removed = this._queueItems.splice(start, n, ...add);
        this._itemIDs.splice(start, n, ...add.map((q) => q.item.id));
        inst._emit('queueItemsDidChange');
        return removed;
      },
      _set(items) { this._queueItems = items.map((it) => ({item: it, isAutoplay: false})); this._itemIDs = items.map((it) => it.id); },
    },
    _mediaItemPlayback: {playOptions: new Map()},
    calls: [],
    playerVolume: 1,
    get isPlaying() { return this.playbackState === PS.playing; },
    get volume() { return audio.volume; },
    set volume(v) { this.playerVolume = v; audio.volume = v; },
    addEventListener(n, f) { (L[n] = L[n] || []).push(f); },
    _emit(n, e) { for (const f of L[n] || []) f(e || {}); },
    _state(s) { this.playbackState = s; this._emit('playbackStateDidChange', {state: s}); },
    _go(i) {
      this.queue._position = i;
      this.nowPlayingItem = this.queue.items[i];
      const po = this._mediaItemPlayback.playOptions.get(this.nowPlayingItem.id);
      this._mediaItemPlayback.playOptions.delete(this.nowPlayingItem.id);
      this.currentPlaybackTime = (po && po.startTime) || 0; this.currentPlaybackDuration = DUR;
      audio.volume = this.playerVolume;  // like MusicKit's Object.assign(player, playerState)
      this._emit('nowPlayingItemDidChange'); this._emit('queuePositionDidChange');
      this._state(PS.loading);
      audio.play().catch(() => {});      // no src: rejects, but goes through the page's play hook
      const it = this.nowPlayingItem;
      setTimeout(() => { if (this.nowPlayingItem === it) this._state(PS.playing); }, 100);
    },
    _song(id) {
      return {id: id, type: 'songs', playbackDuration: DUR * 1000,
              attributes: {name: 'Song ' + id, artistName: 'Stub', albumName: 'Stub Album', durationInMillis: DUR * 1000,
                           playParams: {id: id, kind: 'song'}}};
    },
    async setStationQueue(o) {
      this.calls.push({setStationQueue: o});
      return this.setQueue({songs: ['st1', 'st2', 'st3'], startPlaying: o.startPlaying});
    },
    services: {itemLoader: {createAutoplayStation: async (descs, opts) => {
      inst.calls.push({createAutoplayStation: descs, opts: opts});
      return {station: {id: 'ra.seeded', type: 'stations', attributes: {name: 'Seeded'}}};
    }}},
    async setQueue(o) {
      if (o.item || o.station) {
        this.calls.push({setQueue: o.item ? {item: o.item.id} : {station: o.station}});
        o = {songs: ['st1', 'st2', 'st3'], startPlaying: o.startPlaying};
      }
      this.calls.push({setQueueOpts: {startWith: o.startWith, startPlaying: o.startPlaying, startTime: o.startTime}});
      if (this.nowPlayingItem) {  // like replaceQueue: stop the current item
        this.nowPlayingItem = null; this._state(PS.stopped); this._emit('nowPlayingItemDidChange');
      }
      this.queue._set((o.songs || [o.song]).map((id) => id.startsWith('i.')
        ? {id: id, type: 'library-songs', relationships: {albums: {data: [{id: 'l.9', type: 'library-albums'}]}},
           attributes: {name: 'Lib ' + id, artistName: 'Stub', albumName: 'Stub Album', durationInMillis: DUR * 1000,
                        playParams: {id: id, kind: 'song', isLibrary: true, catalogId: id.slice(2)}}}
        : this._song(id)));
      this.queue._position = o.startWith === undefined ? -1 : o.startWith;
      this._emit('queueItemsDidChange');
      if (o.startPlaying) await this.play();
    },
    async play() {
      if (this.nowPlayingItem) this._state(PS.playing);
      else if (this.queue.length) this._go(Math.max(0, this.queue.position));
    },
    async pause() { this._state(PS.paused); },
    async stop() { this._state(PS.stopped); },
    async playLater(o) {  // like MusicKit: one unresolvable id rejects the whole batch
      const bad = o.songs.filter((id) => id.startsWith('bad'));
      if (bad.length) {
        const err = new Error('One or more items could not be resolved: ' + bad.join(', '));
        err.errorCode = 'NOT_FOUND'; throw err;
      }
      this.queue.spliceQueueItems(this.queue.length, 0, o.songs.map((id) => ({item: this._song(id), isAutoplay: false})));
    },
    async seekToTime(t) { this.currentPlaybackTime = t; this._emit('playbackTimeDidChange'); },
    async skipToNextItem() { if (this.queue.position + 1 < this.queue.items.length) this._go(this.queue.position + 1); },
    async changeToMediaAtIndex(i) { this._go(i); },
    async skipToPreviousItem() {},
    api: {music: async function (path, opts) {
      if (path === '/stub/range') {
        const r = await fetch(opts.url, {headers: new Headers({Range: 'bytes=0-3'})});
        return {data: {status: r.status, body: await r.text()}};
      }
      if (path === '/stub/volume') return {data: {element: audio.volume, music: inst.volume}};
      if (path === '/stub/echo') return {data: {params: opts, fetchOptions: arguments[2] || null}};
      if (path === '/stub/empty') return {request: {}, response: {status: 204}, data: undefined};
      if (path === '/stub/404') {
        const err = new Error(''); err.errorCode = 'NOT_FOUND'; err.description = '';
        err.data = {status: 404}; throw err;
      }
      if (path === '/stub/calls') return {data: {calls: inst.calls, playOptions: Array.from(inst._mediaItemPlayback.playOptions)}};
      if (path === '/v1/catalog/us/artists/AR1') return {data: {data: [{id: 'AR1', type: 'artists',
        relationships: {station: {data: [{id: 'ra.AR1', type: 'stations'}]}}}]}};
      if (path === '/v1/catalog/us/albums/AL1/tracks' || path === '/v1/me/library/playlists/p.X/tracks')
        return {data: {data: Array.from({length: 12}, (_, k) => ({id: 'T' + k,
          type: path.includes('library') ? 'library-songs' : 'songs'})).concat([{id: 'MV', type: 'music-videos'}])}};
      if (path === '/v1/catalog/us/songs') {
        await new Promise((r) => setTimeout(r, 300));  // arrives after the item event
        return {data: {data: String(opts.ids).split(',').map((c) => ({id: c, type: 'songs',
          attributes: {name: 'Song ' + c, url: 'https://music.apple.com/us/album/x/55' + c + '?i=' + c},
          relationships: {albums: {data: [{id: '55' + c, type: 'albums'}]},
                          artists: {data: [{id: '77' + c, type: 'artists'}]}}}))}};
      }
      return {data: {data: []}};
    }},
  };
  setInterval(() => {
    if (inst.playbackState !== PS.playing) return;
    inst.currentPlaybackTime += 0.05;
    if (inst.currentPlaybackTime >= DUR) {
      if (inst.queue.position + 1 < inst.queue.items.length) inst._go(inst.queue.position + 1);
      else { inst._state(PS.completed); inst.nowPlayingItem = null; inst._emit('nowPlayingItemDidChange'); }
      return;
    }
    inst._emit('playbackTimeDidChange');
  }, 50);
  window.MusicKit = {
    version: 'stub', PlaybackStates: PS,
    configure: async () => {
      audio = document.createElement('audio');
      audio.id = 'apple-music-player';
      document.body.appendChild(audio);
      audio.addEventListener('volumechange', () => inst._emit('playbackVolumeDidChange'));
      return inst;
    },
    getInstance: () => inst,
  };
  setTimeout(() => document.dispatchEvent(new Event('musickitloaded')), 0);
})();
"""


def test_real_crossfade_stub():
    """Real page JS in QtWebEngine against a stub MusicKit: fade gain on the media element,
    user volume unchanged in `volume` events, seek out of the window restores the volume."""
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        env = sandbox_env(tmp, '[apple]\ndeveloper_token = "%s"\nallow_web_token = false\n'
                               '[playback]\ncrossfade = 2\n' % DUMMY_JWT)
        env["AMLITE_MUSICKIT_URL"] = "data:text/javascript;base64," + base64.b64encode(
            STUB_MUSICKIT.encode()).decode()
        e = Engine([], env=env)
        try:
            rd = e.wait_event("ready", timeout=60)
            check(rd.get("crossfade") == 2, "ready.crossfade %r" % rd)
            vol = lambda: e.ok("api", path="/stub/volume")
            check(e.ok("setCrossfade", seconds=3) == {"seconds": 3}, "setCrossfade")
            check(not e.request("setCrossfade", seconds="3")["ok"], "setCrossfade rejects strings")
            check(e.ok("setCrossfade", seconds=2) == {"seconds": 2}, "setCrossfade back to 2")
            m = e.mark()
            e.ok("volume", value=0.5)
            e.drain(0.3)
            check([x["value"] for x in e.evs("volume", m)] == [0.5], "one volume event: %r" % e.evs("volume", m))
            m = e.mark()
            e.ok("setQueue", kind="songs", ids=["1", "2"])
            e.wait_event("state", lambda x: x["state"] == "playing", since=m)
            check(abs(vol()["element"] - 0.5) < 0.01, "full volume at start")
            e.wait_event("time", lambda x: x["position"] >= 7.0, since=m, timeout=15)
            v = vol()
            check(0.02 < v["element"] < 0.45, "fading out near the end: %r" % v)
            # seek back out of the fade window -> user volume again
            m2 = e.mark()
            e.ok("seek", position=2)
            e.drain(0.2)
            check(abs(vol()["element"] - 0.5) < 0.01, "seek back restores the volume")
            # a volume change during a fade: reported once as the user's volume, fade kept
            e.wait_event("time", lambda x: x["position"] >= 6.5, since=m2, timeout=15)
            m3 = e.mark()
            e.ok("volume", value=0.8)
            check(vol()["element"] < 0.75, "fade still applied after a volume change: %r" % vol())
            # natural transition: fade-out, then fade-in on song 2
            e.wait_event("item", lambda x: x["item"] and x["item"]["id"] == "2", since=m2, timeout=15)
            v0 = vol()["element"]
            check(v0 < 0.4, "next item starts faded in from (near) silence: %.3f" % v0)
            e.drain(2.5)  # fade-in = min(2, 3) s
            check(abs(vol()["element"] - 0.8) < 0.01, "fade-in completes at the user volume")
            # pause mid fade-out -> user volume
            e.wait_event("time", lambda x: x["position"] >= 6.5, since=e.mark(), timeout=15)
            check(vol()["element"] < 0.75, "fading out the last item")
            e.ok("pause")
            check(abs(vol()["element"] - 0.8) < 0.01, "pause restores the volume")
            e.drain(0.3)
            check([x["value"] for x in e.evs("volume", m3)] == [0.8], "volume events: %r" % e.evs("volume", m3))
            check(not e.evs("volume", m) or [x["value"] for x in e.evs("volume", m)] == [0.8],
                  "no volume events from fading: %r" % e.evs("volume", m))
            # library songs: catalog albumId/artistId looked up for queue items
            m = e.mark()
            e.ok("setQueue", kind="songs", ids=["i.42", "i.43"])
            it = e.wait_event("item", lambda x: x["item"] and x["item"]["id"] == "i.42", since=m)["item"]
            check(it.get("catalogId") == "42", "library item catalogId: %r" % it)
            it2 = e.wait_event("item", lambda x: x["item"] and x["item"].get("albumId") == "5542", since=m, timeout=5)
            check(it2["item"]["id"] == "i.42" and it2["item"]["artistId"] == "7742", "enriched item: %r" % it2)
            q = e.ok("getQueue")["items"]
            check([x.get("albumId") for x in q] == ["5542", "5543"], "getQueue catalog albumIds: %r" % q)
            e.ok("pause")
            e.finish(timeout=20)
        finally:
            e.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# STUB_MUSICKIT plus what the mixer needs: exact positions on the main player and a second
# instance (the tail deck) with a fake media element that runs on the wall clock.
STUB_MIX_MUSICKIT = STUB_MUSICKIT + r"""
(function () {
  const main = window.MusicKit.getInstance();
  const first = window.MusicKit.configure;
  let real = null;
  const log = main.mixLog = [];
  // like a full song: only the start is loaded, and setting currentTime stops at what is
  const el = {base: 0, at: null, volume: 1, playbackRate: 1, seeking: false, ended: false,
    readyState: 4, duration: 40, loaded: 5,
    get buffered() { return {length: 1, start: () => 0, end: () => this.loaded}; },
    get paused() { return this.at === null; },
    get currentTime() { return this.base + (this.at === null ? 0 : (performance.now() - this.at) / 1000); },
    set currentTime(v) { this.base = Math.min(v, this.loaded); if (this.at !== null) this.at = performance.now(); },
    pause() { this.base = this.currentTime; this.at = null; log.push('tail paused'); }};
  const tail = {isAuthorized: false, _mediaItemPlayback: {_currentPlayer: {audio: el}},
    addEventListener() {},
    async setQueue(o) { log.push('tail load ' + o.song); el.pause(); el.base = 0; el.loaded = 5; },
    async seekToTime(t) { el.loaded = Math.min(el.duration, t + 30); el.currentTime = t; },
    async play() { el.at = performance.now(); },
    async stop() { log.push('tail stopped'); }};
  const skip = main.skipToNextItem;
  main.skipToNextItem = async function () { log.push('skip at tail volume ' + el.volume.toFixed(2)); return skip.call(this); };
  window.MusicKit.enableMultipleInstances = () => {};
  window.MusicKit.configure = async (o) => {
    if (real) return tail;
    real = await first(o);
    main._mediaItemPlayback._currentPlayer = {audio: {get currentTime() { return main.currentPlaybackTime; }}};
    return real;
  };
  const api = main.api.music;
  main.api.music = async function (path) {
    if (path === '/stub/mix') return {data: {log: log, tailVolume: el.volume}};
    return api.apply(this, arguments);
  };
})();
"""


def test_real_mix_stub():
    """Real page JS against a stub with two instances: the tail deck takes over the end of
    the song and the main deck skips early; pause stops the tail; off for sleep-at-end."""
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        env = sandbox_env(tmp, '[apple]\ndeveloper_token = "%s"\nallow_web_token = false\n'
                               '[playback]\ncrossfade = 4\n' % DUMMY_JWT)
        src = STUB_MIX_MUSICKIT.replace("const DUR = 8;", "const DUR = 40;")  # mixing needs >= 30 s
        env["AMLITE_MUSICKIT_URL"] = "data:text/javascript;base64," + base64.b64encode(src.encode()).decode()
        e = Engine([], env=env)
        try:
            e.wait_event("ready", timeout=60)

            def mix_log():
                return e.ok("api", path="/stub/mix")["log"]

            # sleep timer "end of song": no tail deck
            e.ok("setStopAfterCurrent", on=True)
            e.ok("setQueue", kind="songs", ids=["a", "b", "c"], startIndex=0)
            e.ok("seek", position=30)
            time.sleep(2)
            assert mix_log() == [], mix_log()
            e.ok("setStopAfterCurrent", on=False)

            # normal: lines up, hands over, skips early, tail fades and stops
            t0 = time.monotonic()
            e.wait_event("item", timeout=15, pred=lambda ev: ev["item"]["id"] == "b")
            took = time.monotonic() - t0
            assert took < 7.5, "next song only started after %.1f s" % took
            time.sleep(6)
            log = mix_log()
            assert "tail load a" in log, log
            assert "skip at tail volume 1.00" in log, log
            assert "tail stopped" in log[log.index("skip at tail volume 1.00"):], log

            # pause while the tail is lined up: it is stopped, and nothing skips
            n = len(mix_log())
            e.ok("seek", position=28)
            time.sleep(2.5)
            e.ok("pause")
            time.sleep(0.5)
            log = mix_log()[n:]
            assert "tail load b" in log and "tail stopped" in log, log
            assert not any(x.startswith("skip") for x in log), log
        finally:
            e.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def stub_engine(tmp, crossfade=0):
    env = sandbox_env(tmp, '[apple]\ndeveloper_token = "%s"\nallow_web_token = false\n'
                           '[playback]\ncrossfade = %s\n' % (DUMMY_JWT, crossfade))
    env["AMLITE_MUSICKIT_URL"] = "data:text/javascript;base64," + base64.b64encode(
        STUB_MUSICKIT.encode()).decode()
    e = Engine([], env=env)
    e.wait_event("ready", timeout=60)
    return e


def test_real_unavailable_ids():
    """playLater: ids Apple can't resolve are left out instead of rejecting the whole batch."""
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        e = stub_engine(tmp)
        try:
            ids = lambda: [x["id"] for x in e.ok("getQueue")["items"]]
            e.ok("setQueue", kind="songs", ids=["a"], startIndex=0)
            e.ok("playLater", ids=["b", "bad1", "c", "bad2"])
            check(ids() == ["a", "b", "c"], "available ids added: %r" % ids())
            r = e.request("playLater", ids=["bad1"])
            check(not r["ok"] and "could not be resolved" in r["error"], "nothing available is an error: %r" % r)
            check(ids() == ["a", "b", "c"], "queue unchanged: %r" % ids())
        finally:
            e.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def test_real_queue_stub():
    """Real page JS against the stub MusicKit: api method/body, queue editing through
    Queue.spliceQueueItems, startStation, setQueue startTime / paused."""
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        e = stub_engine(tmp)
        try:
            calls = lambda: e.ok("api", path="/stub/calls")
            # api: GET stays a plain call, POST/PUT/DELETE pass fetchOptions; empty body -> {}
            r = e.ok("api", path="/stub/echo", params={"a": "1"})
            check(r["params"] == {"a": "1"} and r["fetchOptions"] == {}, "GET without fetchOptions: %r" % r)
            r = e.ok("api", path="/stub/echo", method="put", params={}, body={"type": "rating", "attributes": {"value": 1}})
            fo = r["fetchOptions"]["fetchOptions"]
            check(fo["method"] == "PUT" and json.loads(fo["body"]) == {"type": "rating", "attributes": {"value": 1}}
                  and fo["headers"]["Content-Type"] == "application/json", "PUT fetchOptions: %r" % fo)
            r = e.ok("api", path="/stub/echo", method="DELETE", body=None)
            check(r["fetchOptions"]["fetchOptions"] == {"method": "DELETE"}, "DELETE without body: %r" % r)
            check(e.ok("api", path="/stub/empty", method="POST") == {}, "empty response -> {}")
            r = e.request("api", path="/stub/404")
            check(not r["ok"] and "404" in r["error"], "HTTP status in errors: %r" % r)
            check(not e.request("api", path="/stub/echo", method="PATCH")["ok"], "bad method")
            check(not e.request("api", path="/stub/echo", method="POST", body=[1])["ok"], "array body")

            # queue editing
            m = e.mark()
            e.ok("setQueue", kind="songs", ids=["a", "b", "c", "d", "e", "f"], startIndex=2)
            e.wait_event("state", lambda x: x["state"] == "playing", since=m)
            ids = lambda: [x["id"] for x in e.ok("getQueue")["items"]]
            m = e.mark()
            check(e.ok("removeFromQueue", index=4) == {}, "removeFromQueue")
            check(e.wait_event("queue", lambda x: x["length"] == 5, since=m)["position"] == 2, "queue event")
            check(ids() == ["a", "b", "c", "d", "f"], "removed: %r" % ids())
            e.ok("removeFromQueue", index=0)
            q = e.ok("getQueue")
            check(q["position"] == 1 and q["items"][1]["id"] == "c", "position follows after removing a played item")
            e.ok("moveInQueue", **{"from": 3, "to": 2})
            check(ids() == ["b", "c", "f", "d"], "moved: %r" % ids())
            for cmd, f in (("removeFromQueue", {"index": 1}), ("removeFromQueue", {"index": 9}),
                           ("moveInQueue", {"from": 0, "to": 3}), ("moveInQueue", {"from": 3, "to": 0}),
                           ("moveInQueue", {"from": 1, "to": 2})):
                check(not e.request(cmd, **f)["ok"], "%s %r must fail" % (cmd, f))
            m = e.mark()
            e.ok("next")
            check(e.wait_event("item", lambda x: x["item"] is not None, since=m)["item"]["id"] == "f", "next follows the edit")
            m = e.mark()
            e.ok("clearQueue")
            check(e.wait_event("queue", lambda x: x["length"] == 3, since=m)["position"] == 2, "cleared")
            check(ids() == ["b", "c", "f"], "clearQueue keeps current: %r" % ids())

            # stations
            def last_calls(n):
                return calls()["calls"][-n:]
            m = e.mark()
            e.ok("startStation", kind="song", ids=["s9"])
            e.wait_event("state", lambda x: x["state"] == "playing", since=m)
            check({"setStationQueue": {"song": "s9", "startPlaying": True}} in last_calls(3), "song station: %r" % last_calls(3))
            e.ok("startStation", kind="artist", ids=["AR1"])
            check({"setQueue": {"station": "ra.AR1"}} in last_calls(3), "artist station via relationship: %r" % last_calls(3))
            e.ok("startStation", kind="artist", ids=["AR2"])
            check({"setStationQueue": {"artist": "AR2", "startPlaying": True}} in last_calls(3), "artist fallback")
            e.ok("startStation", kind="album", ids=["AL1"])
            c = last_calls(3)
            seeds = [x for x in c if "createAutoplayStation" in x]
            check(seeds and len(seeds[0]["createAutoplayStation"]) == 10
                  and all(d["kind"] == "song" and d["id"].startswith("T") for d in seeds[0]["createAutoplayStation"]),
                  "album station seeds: %r" % c)
            check({"setQueue": {"item": "ra.seeded"}} in c, "seeded station queued")
            e.ok("startStation", kind="playlist", ids=["p.X"])
            check(any("createAutoplayStation" in x for x in last_calls(3)), "library playlist station")
            check(not e.request("startStation", kind="genre", ids=["x"])["ok"], "bad kind")
            check(not e.request("startStation", kind="song")["ok"], "missing ids")

            # setQueue startTime: the start time goes to the item that will play (not startWith+1)
            m = e.mark()
            e.ok("setQueue", kind="songs", ids=["x1", "x2", "x3"], startIndex=1, startTime=3.5)
            e.wait_event("item", lambda x: x["item"] and x["item"]["id"] == "x2", since=m)
            tm = e.wait_event("time", lambda x: x["position"] > 0, since=m)
            check(3.5 <= tm["position"] < 4.5, "started at startTime: %r" % tm)
            e.wait_event("state", lambda x: x["state"] == "playing", since=m)
            opts = [x["setQueueOpts"] for x in calls()["calls"] if "setQueueOpts" in x][-1]
            check(opts.get("startPlaying") is False and "startTime" not in opts, "MusicKit setQueue opts: %r" % opts)
            # paused: prepared, item/queue/state/time reported, play starts at startTime
            m = e.mark()
            e.ok("setQueue", kind="songs", ids=["y1", "y2"], startTime=2, paused=True)
            e.drain(0.5)
            it = e.wait_event("item", lambda x: x["item"], since=m)["item"]
            check(it["id"] == "y1", "prepared item: %r" % it)
            sts = [x["state"] for x in e.evs("state", m)]
            check(sts[-1] == "paused" and "playing" not in sts, "prepared state: %r" % sts)
            check(e.evs("time", m)[-1]["position"] == 2, "prepared time")
            check(e.ok("getQueue")["position"] == 0, "prepared queue position")
            m = e.mark()
            e.ok("seek", position=5)
            check(e.wait_event("time", since=m)["position"] == 5, "seek while prepared")
            check(calls()["playOptions"] == [["y1", {"startTime": 5}]], "playOptions: %r" % calls()["playOptions"])
            m = e.mark()
            e.ok("play")
            e.wait_event("state", lambda x: x["state"] == "playing", since=m)
            tm = e.wait_event("time", lambda x: x["position"] > 0, since=m)
            check(5 <= tm["position"] < 6, "plays from the prepared time: %r" % tm)
            e.ok("pause")
            e.finish(timeout=20)
        finally:
            e.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


# Runs Apple's live musickit.js (configured with a dummy, unsigned developer token: no API
# access, no playback) and drives the MusicKit v3 internals the engine's queue editing,
# startTime and stations rely on, so a MusicKit update that breaks them is noticed.
MUSICKIT_INTERNALS_PY = r'''import json, sys, os
os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
from PySide6.QtCore import QUrl, QTimer
from PySide6.QtWidgets import QApplication
from PySide6.QtWebEngineCore import QWebEnginePage, QWebEngineProfile

JWT = sys.argv[1]
app = QApplication([])
prof = QWebEngineProfile()
page = QWebEnginePage(prof)
page.javaScriptConsoleMessage = lambda *a: None
JS = r"""
window.__out = null;
document.addEventListener('musickitloaded', async () => {
  const out = {version: MusicKit.version};
  try {
    const music = await MusicKit.configure({developerToken: TOKEN, app: {name: 't', build: '1'}, suppressErrorDialog: true});
    out.configured = true;
    out.hasSetStationQueue = typeof music.setStationQueue;
    out.hasItemLoader = !!(music.services && music.services.itemLoader && typeof music.services.itemLoader.createAutoplayStation);
    out.mipPlayOptions = !!(music._mediaItemPlayback && music._mediaItemPlayback.playOptions instanceof Map);
    const pc = music.getPlaybackController ? music.getPlaybackController() : music._playbackController;
    const q = music.queue || (pc && pc.queue);
    out.queueClass = q && q.constructor && q.constructor.name;
    out.methods = ['spliceQueueItems', 'splice', 'clearAfterCurrent', 'item'].map((m) => [m, typeof (q && q[m])]);
    const mk = (id) => new MusicKit.MediaItem({id: id, type: 'songs', attributes: {name: id, durationInMillis: 1000,
                                               playParams: {id: id, kind: 'song'}}});
    const its = ['a', 'b', 'c', 'd', 'e', 'f'].map(mk);
    out.playable = its[0].isPlayable;
    let changes = 0, mods = [];
    music.addEventListener('queueItemsDidChange', () => changes++);
    q.splice(0, 0, its);
    out.afterInsert = q.items.map((x) => x.id);
    q.position = 2;
    out.pos = q.position;
    // removeFromQueue(4)
    q.spliceQueueItems(4, 1, []);
    out.afterRemove = q.items.map((x) => x.id);
    // remove a played item, fix position like the engine
    const pos = q.position; q.spliceQueueItems(0, 1, []); q._position = pos - 1;
    out.afterRemovePlayed = [q.items.map((x) => x.id), q.position, q.currentItem && q.currentItem.id];
    // moveInQueue(from 3 -> to 2)
    const moved = q.spliceQueueItems(3, 1); q.spliceQueueItems(2, 0, moved);
    out.afterMove = q.items.map((x) => x.id);
    out.itemIDs = q._itemIDs.slice();
    out.next = [q.nextPlayableItemIndex, q.nextPlayableItem && q.nextPlayableItem.id];
    // clearQueue
    const st = q.position + 1; q.spliceQueueItems(st, q.items.length - st);
    out.afterClear = [q.items.map((x) => x.id), q.position];
    out.queueItemsDidChange = changes;
  } catch (e) { out.error = String(e && (e.stack || e.message) || e); }
  window.__out = out;
});
const s = document.createElement('script'); s.src = 'https://js-cdn.music.apple.com/musickit/v3/musickit.js'; document.head.appendChild(s);
""".replace("TOKEN", json.dumps(JWT))
page.setHtml("<!DOCTYPE html><html><head><script>%s</script></head><body></body></html>" % JS, QUrl("https://amlite.localhost/"))
n = [0]
def poll():
    n[0] += 1
    def got(v):
        if v or n[0] > 120:
            print(v); app.quit()
    page.runJavaScript("window.__out && JSON.stringify(window.__out)", 0, got)
t = QTimer(); t.timeout.connect(poll); t.start(500)
app.exec()
'''


def test_real_musickit_internals():
    """Needs network (js-cdn.music.apple.com), like test_real_invalid_token."""
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        env = sandbox_env(tmp)
        r = subprocess.run([sys.executable, "-I", "-c", MUSICKIT_INTERNALS_PY, DUMMY_JWT], env=env,
                           capture_output=True, text=True, timeout=120)
        line = (r.stdout.strip().splitlines() or [""])[-1]
        try:
            out = json.loads(line)
        except ValueError:
            raise Fail("no result (network?): %r / %s" % (line, r.stderr[-1500:]))
        print("    MusicKit %s" % out.get("version"))
        check(not out.get("error"), "error: %s" % out.get("error"))
        check(out["hasSetStationQueue"] == "function" and out["hasItemLoader"], "setStationQueue / itemLoader")
        check(out["mipPlayOptions"], "_mediaItemPlayback.playOptions Map")
        check(dict(out["methods"])["spliceQueueItems"] == "function", "Queue.spliceQueueItems")
        check(out["afterRemove"] == ["a", "b", "c", "d", "f"], "remove")
        check(out["afterRemovePlayed"] == [["b", "c", "d", "f"], 1, "c"], "remove before current + _position")
        check(out["afterMove"] == ["b", "c", "f", "d"] and out["itemIDs"] == out["afterMove"], "move keeps _itemIDs")
        check(out["next"] == [2, "f"], "nextPlayableItem follows the edit: %r" % out["next"])
        check(out["afterClear"] == [["b", "c"], 1], "clear after current")
        check(out["queueItemsDidChange"] >= 5, "queueItemsDidChange published")
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def test_session_file():
    """Saved MusicKit session: 0600, only music.* keys, empty dict deletes it."""
    sys.path.insert(0, HERE)
    import importlib

    eng = importlib.import_module("engine")
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    old = os.environ.get("XDG_DATA_HOME")
    try:
        os.environ["XDG_DATA_HOME"] = tmp
        eng.save_session({"music.abc.media-user-token": "tok", "music.abc.itua": "us"})
        path = eng.session_path()
        check(os.stat(path).st_mode & 0o777 == 0o600, "session file is 0600")
        check(eng.load_session() == {"music.abc.media-user-token": "tok", "music.abc.itua": "us"}, "round trip")
        with open(path, "w") as f:
            f.write('{"music.x": "1", "evil": "2"}')
        check(eng.load_session() == {"music.x": "1"}, "non-music keys ignored on load")
        eng.save_session({})
        check(not os.path.exists(path), "empty session deletes the file")
        check(eng.load_session() == {}, "missing file -> {}")
    finally:
        if old is None:
            os.environ.pop("XDG_DATA_HOME", None)
        else:
            os.environ["XDG_DATA_HOME"] = old
        shutil.rmtree(tmp, ignore_errors=True)


def test_web_token_extract():
    """Offline: find the web player's token in HTML or in a referenced JS bundle."""
    sys.path.insert(0, HERE)
    import importlib

    eng = importlib.import_module("engine")

    def b64(d):
        return base64.urlsafe_b64encode(json.dumps(d).encode()).rstrip(b"=").decode()

    good = b64({"alg": "ES256", "kid": "K"}) + "." + b64({"iss": "T", "exp": int(time.time()) + 90 * 86400}) + ".c2lnbmF0dXJlc2lnbmF0dXJlc2ln"
    expired = b64({"alg": "ES256"}) + "." + b64({"iss": "T", "exp": int(time.time()) - 10}) + ".c2lnbmF0dXJlc2lnbmF0dXJlc2ln"
    html = '<script type="module" src="/assets/index~abc123.js"></script><meta content="%s">' % expired
    fetched = []

    other = b64({"typ": "JWT", "alg": "ES256", "kid": "OTHER"}) + "." + b64({"iss": "T", "exp": int(time.time()) + 90 * 86400}) + ".b3RoZXJzaWduYXR1cmVvdGhlcnNpZ24"
    good = b64({"typ": "JWT", "alg": "ES256", "kid": "K"}) + "." + b64({"iss": "T", "exp": int(time.time()) + 90 * 86400}) + ".c2lnbmF0dXJlc2lnbmF0dXJlc2ln"

    def fetch(path):
        fetched.append(path)
        # a decoy JWT first; the real one is the variable passed as developerToken
        return 'const U_e="%s",$a="%s";n({developerToken:$a,app:x})' % (other, good)

    check(eng.extract_web_token(html, fetch) == good, "token found in bundle")
    check(fetched == ["/assets/index~abc123.js"], "fetched the index bundle only: %r" % fetched)
    check(eng.extract_web_token("<p>nothing</p>", fetch) is None, "no token -> None")
    check(eng.extract_web_token('<x a="%s">' % good, lambda p: "") == good, "inline token")


DUMMY_JWT = ("eyJhbGciOiJFUzI1NiIsImtpZCI6IkRVTU1ZS0VZMDAifQ."
             "eyJpc3MiOiJEVU1NWVRFQU0wIiwiaWF0IjoxNzAwMDAwMDAwLCJleHAiOjE5MDAwMDAwMDB9."
             "ZHVtbXlzaWduYXR1cmU")


def test_real_invalid_token():
    # well-formed but unsigned JWT (Apple answers 401), then a non-JWT string
    # (MusicKit.configure itself rejects it)
    for tok in (DUMMY_JWT, "not-a-real-token"):
        print("    token %s..." % tok[:16])
        _real_invalid_token(tok)


def _real_invalid_token(token):
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        e = Engine([], env=sandbox_env(tmp, '[apple]\ndeveloper_token = "%s"\n' % token))
        try:
            # a request sent before the page is up must still get exactly one answer
            rid = e.next_id
            e.send_raw(json.dumps({"id": rid, "cmd": "play"}))
            e.next_id += 1
            log = e.wait_event("log", lambda x: "musickit.js loaded" in x["message"], timeout=60)
            print("    %s" % log["message"])
            err = e.wait_event("error", lambda x: x["fatal"], timeout=60)
            print("    fatal error event: %s" % err["message"])
            check("token" in err["message"].lower(), "error should mention the token")
            deadline = time.monotonic() + 5
            while rid not in e.responses:
                check(time.monotonic() < deadline, "queued request never answered")
                e._pump(0.2)
            check(not e.responses[rid]["ok"], "queued request should fail")
            check(not e.evs("ready"), "must not report ready with an invalid token")
            r = e.request("getQueue")
            check(not r["ok"], "post-fatal request should fail")
            check(e.p.poll() is None, "engine died instead of reporting the error")
            check(os.path.isdir(os.path.join(tmp, "data", "amlite", "engine-profile")), "profile dir")
            e.finish(timeout=20)
        finally:
            e.kill()
    finally:
        shutil.rmtree(tmp, ignore_errors=True)


def test_token_signing():
    """ES256 developer token from a .p8 key, plus the cache file."""
    sys.path.insert(0, HERE)
    import importlib

    eng = importlib.import_module("engine")
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    from cryptography.hazmat.primitives.asymmetric.utils import encode_dss_signature

    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    old = {k: os.environ.get(k) for k in ("XDG_DATA_HOME", "XDG_CONFIG_HOME")}
    try:
        os.environ["XDG_DATA_HOME"] = os.path.join(tmp, "data")
        os.environ["XDG_CONFIG_HOME"] = os.path.join(tmp, "config")
        key = ec.generate_private_key(ec.SECP256R1())
        p8 = os.path.join(tmp, "AuthKey_TESTKEY123.p8")
        with open(p8, "wb") as f:
            f.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                      serialization.NoEncryption()))
        cfg = {"apple": {"team_id": "TEAMID1234", "key_id": "TESTKEY123", "private_key_path": p8}}
        tok, err = eng.resolve_developer_token(cfg)
        check(err is None and tok, "signing failed: %s" % err)
        h, p = eng.jwt_claims(tok)
        check(h == {"alg": "ES256", "kid": "TESTKEY123"}, "header %r" % h)
        check(p["iss"] == "TEAMID1234" and abs(p["iat"] - time.time()) < 60, "payload %r" % p)
        check(abs(p["exp"] - p["iat"] - 180 * 86400) < 2, "exp = iat + 180 days")
        hp, sig = tok.rsplit(".", 1)
        raw = eng._b64url_dec(sig)
        check(len(raw) == 64, "raw r||s signature")
        key.public_key().verify(encode_dss_signature(int.from_bytes(raw[:32], "big"),
                                                     int.from_bytes(raw[32:], "big")),
                                hp.encode(), ec.ECDSA(hashes.SHA256()))
        cache = os.path.join(tmp, "data", "amlite", "devtoken")
        check(os.path.isfile(cache) and oct(os.stat(cache).st_mode & 0o777) == "0o600", "cache file 0600")
        tok2, _ = eng.resolve_developer_token(cfg)
        check(tok2 == tok, "cached token reused")
        cfg["apple"]["key_id"] = "OTHERKEY99"
        tok3, _ = eng.resolve_developer_token(cfg)
        check(tok3 != tok and eng.jwt_claims(tok3)[0]["kid"] == "OTHERKEY99", "cache invalidated on key change")
        check(eng.resolve_developer_token({"apple": {"developer_token": " abc "}}) == ("abc", None),
              "config token wins")
        t, err = eng.resolve_developer_token({})
        check(t is None and "no developer token" in err, "no token")
        t, err = eng.resolve_developer_token({"apple": {"team_id": "T", "key_id": "K",
                                                        "private_key_path": "/nonexistent.p8"}})
        check(t is None and "cannot sign" in err, "bad key path")
    finally:
        for k, v in old.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        shutil.rmtree(tmp, ignore_errors=True)


def test_real_segment_retry():
    """A dropped song download is retried and logged; "quit" stops playback first."""
    hits = []

    class Flaky(http.server.BaseHTTPRequestHandler):
        def cors(self):
            self.send_header("Access-Control-Allow-Origin", "*")
            self.send_header("Access-Control-Allow-Headers", "Range")
            self.send_header("Access-Control-Allow-Private-Network", "true")

        def do_OPTIONS(self):
            self.send_response(204)
            self.cors()
            self.end_headers()

        def do_GET(self):
            hits.append(self.headers.get("Range"))
            if len(hits) <= 2:  # hang up without an answer
                self.close_connection = True
                return
            self.send_response(206)
            self.cors()
            self.send_header("Content-Length", "4")
            self.end_headers()
            self.wfile.write(b"song")

        def log_message(self, *a):
            pass

    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Flaky)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    tmp = tempfile.mkdtemp(prefix="amlite-test-", dir=SCRATCH)
    try:
        e = stub_engine(tmp)
        try:
            got = e.ok("api", path="/stub/range", params={"url": "http://127.0.0.1:%d/a" % srv.server_port},
                       timeout=30)
            check(got == {"status": 206, "body": "song"}, "retried download: %r" % got)
            check(hits == ["bytes=0-3"] * 3, "attempts: %r" % hits)
            e.wait_event("log", lambda x: x["message"].startswith("song download failed"))
            e.ok("setQueue", kind="songs", ids=["1"])
            e.wait_event("state", lambda x: x["state"] == "playing")
            m = e.mark()
            e.ok("quit")
            e.wait_event("state", lambda x: x["state"] == "stopped", since=m)
            check(e.p.wait(timeout=5) == 0, "engine exit status")
        finally:
            e.kill()
    finally:
        srv.shutdown()
        shutil.rmtree(tmp, ignore_errors=True)


SCRATCH = os.environ.get("AMLITE_TEST_TMP") or None

TESTS = [test_token_signing, test_web_token_extract, test_session_file, test_crossfade_config, test_mock_api,
         test_mock_auth, test_mock_playback, test_mock_auto_advance, test_mock_protocol_errors, test_mock_quality,
         test_mock_crossfade_unit, test_mock_crossfade, test_mock_browse_api, test_mock_queue_edit,
         test_mock_station_and_resume, test_mock_artist_api, test_mock_library_writes_ratings,
         test_mock_search_radio_foryou, test_mock_eof_exits,
         test_real_no_token, test_real_crossfade_stub, test_real_mix_stub, test_real_unavailable_ids, test_real_queue_stub,
         test_real_musickit_internals,
         test_real_invalid_token, test_real_segment_retry]


def main():
    sel = None
    if "-k" in sys.argv:
        sel = sys.argv[sys.argv.index("-k") + 1]
    failed = 0
    ran = 0
    for t in TESTS:
        if sel and sel not in t.__name__:
            continue
        if t.__name__.startswith("test_real") and os.environ.get("AMLITE_SKIP_REAL"):
            print("SKIP %s" % t.__name__)
            continue
        ran += 1
        t0 = time.monotonic()
        try:
            t()
            print("PASS %s (%.1fs)" % (t.__name__, time.monotonic() - t0), flush=True)
        except Exception:
            failed += 1
            print("FAIL %s (%.1fs)" % (t.__name__, time.monotonic() - t0), flush=True)
            traceback.print_exc()
    print("\n%d/%d passed" % (ran - failed, ran))
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
