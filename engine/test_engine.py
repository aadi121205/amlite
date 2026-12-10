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
             "artistId", "albumId", "url", "catalogId"}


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


SCRATCH = os.environ.get("AMLITE_TEST_TMP") or None

TESTS = [test_token_signing, test_web_token_extract, test_session_file, test_mock_api, test_mock_auth, test_mock_playback, test_mock_auto_advance,
         test_mock_protocol_errors, test_mock_quality, test_mock_eof_exits, test_real_no_token, test_real_invalid_token]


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
