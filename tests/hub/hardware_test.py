#!/usr/bin/env python3
"""The hub's own hardware through API v2 (docs/peripherals.md), on a live hub.

Run on the hub (standard library only):  python3 -I hardware_test.py [base URL] [--sound]
Every change is put back at the end of its step: settings, the light ring's look, the
LEDs, infrared codes, tokens. Without --sound it makes no sound; with it, it plays one
short beep on the buzzer, and on the 3.5 mm socket two sounds and a recording of
5 s. On a hub with the socket it turns the microphone on for a few seconds; the recording
it makes is deleted. It never learns infrared (that needs a remote).
"""

import json
import sys
import time
import urllib.error
import urllib.request

ARGS = [a for a in sys.argv[1:] if not a.startswith("--")]
BASE = ARGS[0] if ARGS else "http://127.0.0.1"
SOUND = "--sound" in sys.argv
failures = []


def call(method, path, body=None, token=None, expect=None):
    data = json.dumps(body).encode() if body is not None else None
    headers = {"Content-Type": "application/json"} if body is not None else {}
    if token:
        headers["Authorization"] = "Bearer " + token
    req = urllib.request.Request(BASE + path, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            status, payload, ctype = r.status, r.read(), r.headers.get("Content-Type") or ""
    except urllib.error.HTTPError as e:
        status, payload, ctype = e.code, e.read(), e.headers.get("Content-Type") or ""
    js = json.loads(payload) if payload and "json" in ctype else None
    if expect is not None and status != expect:
        ok(f"{method} {path} answers {expect}", False, f"status {status}: {payload[:200]!r}")
    return status, js


def ok(name, cond, detail=""):
    print(("PASS " if cond else "FAIL ") + name + (f"  ({detail})" if detail else ""), flush=True)
    if not cond:
        failures.append(name)


def t_read():
    s, hw = call("GET", "/api/v2/hardware", expect=200)
    ok("hardware resource", bool(hw) and {"buzzer", "light", "leds", "button", "button2", "esphome"} <= set(hw), json.dumps(hw)[:200] if hw else "")
    if hw:
        print("     owners:", {k: hw[k]["owner"] for k in ("buzzer", "light", "leds", "button", "button2")}, "esphome:", hw["esphome"])
        # the buttons are the kernel's on every model: read by the hub itself, never by ESPHome
        ok("buttons read from the kernel", all(hw[k]["owner"] in ("linux", "none") for k in ("button", "button2")) and hw["button2"]["available"], json.dumps({k: hw[k] for k in ("button", "button2")}))
    s, st = call("GET", "/api/v2/settings/hardware", expect=200)
    ok("hardware settings", bool(st) and "sounds" in st and "leds" in st)
    s, ir = call("GET", "/api/v2/ir", expect=200)
    ok("infrared resource", bool(ir) and "codes" in ir)
    return hw, st, ir


def t_settings(before):
    s, after = call("PATCH", "/api/v2/settings/hardware", {"sounds": {"mute": True, "quiet": {"enabled": True, "from": "21:30"}}}, expect=200)
    ok("settings merge", bool(after) and after["sounds"]["mute"] and after["sounds"]["quiet"]["from"] == "21:30" and after["sounds"]["quiet"]["to"] == before["sounds"]["quiet"]["to"])
    s, js = call("PATCH", "/api/v2/settings/hardware", {"sounds": {"quiet": {"from": "25:00"}}})
    ok("a bad time is refused with its field", s == 422 and js and js["error"]["field"] == "sounds.quiet", f"{s} {js}")
    s, js = call("PATCH", "/api/v2/settings/hardware", {"button": {"long": {"action": "call_url", "url": "ftp://x"}}})
    ok("a bad button address is refused", s == 422, f"{s}")
    call("PATCH", "/api/v2/settings/hardware", before, expect=200)
    s, back = call("GET", "/api/v2/settings/hardware", expect=200)
    ok("settings put back", back == before)


def t_tokens():
    s, tk = call("POST", "/api/v2/tokens", {"name": "hardware test"}, expect=201)
    ok("token made, value shown once", bool(tk) and tk.get("token", "").startswith("smhub_"))
    if not tk:
        return
    s, js = call("GET", "/api/v2/hardware", token=tk["token"])
    ok("token reads the hardware", s == 200, f"{s}")
    s, js = call("GET", "/api/v2/tokens", token=tk["token"])
    ok("token cannot manage tokens", s == 403, f"{s}")
    s, js = call("GET", "/api/v2/hardware", token="smhub_wrong")
    ok("a wrong token is refused", s == 401, f"{s}")
    s, js = call("GET", "/api/v2/tokens", expect=200)
    ok("token listed without its value", bool(js) and any(t["id"] == tk["id"] and "token" not in t for t in js))
    call("DELETE", f"/api/v2/tokens/{tk['id']}", expect=204)
    s, js = call("GET", "/api/v2/hardware", token=tk["token"])
    ok("a revoked token is refused", s == 401, f"{s}")


def wait_light(pred, limit=6):
    end = time.time() + limit
    hw = None
    while time.time() < end:
        s, hw = call("GET", "/api/v2/hardware")
        if hw and pred(hw["light"]):
            return hw
        time.sleep(0.5)
    return hw


def t_light(hw):
    l = hw["light"]
    if not l["available"]:
        print("     (no light ring here)")
        return
    if l["owner"] == "esphome" and not l["known"]:
        ok("light state known from ESPHome", False, "ESPHome did not report the light")
        return
    before = {"on": l["on"], "color": l["color"], "brightness": l["brightness"], "effect": l["effect"]}
    s, js = call("PATCH", "/api/v2/hardware/light", {"color": "#00ff00", "brightness": 30, "effect": "None"}, expect=200)
    got = wait_light(lambda x: x["on"] and x["color"] in ("#00ff00",) and abs(x["brightness"] - 30) <= 2)
    ok("light changed and reported back", bool(got) and got["light"]["color"] == "#00ff00", json.dumps(got["light"]) if got else "")
    # the first effect, and Rainbow, which ESPHome's firmware calls "Rainbow Effect": the hub's
    # name goes out and comes back the same
    for e in dict.fromkeys(l["effects"][:1] + [x for x in l["effects"] if x == "Rainbow"]):
        call("PATCH", "/api/v2/hardware/light", {"effect": e}, expect=200)
        got = wait_light(lambda x: x["effect"] == e)
        ok(f"effect {e} shows", bool(got) and got["light"]["effect"] == e, json.dumps(got["light"]) if got else "")
    s, js = call("PATCH", "/api/v2/hardware/light", {"effect": "Not an effect"})
    ok("an unknown effect is refused", s == 422, f"{s}")
    # brightness alone, while the ring is off, turns it on and sticks
    call("PATCH", "/api/v2/hardware/light", {"on": False}, expect=200)
    wait_light(lambda x: not x["on"])
    call("PATCH", "/api/v2/hardware/light", {"brightness": 60}, expect=200)
    got = wait_light(lambda x: x["on"] and abs(x["brightness"] - 60) <= 2)
    ok("brightness while off turns the ring on", bool(got) and got["light"]["on"] and abs(got["light"]["brightness"] - 60) <= 2, json.dumps(got["light"]) if got else "")
    if not l["per_led"]:
        s, js = call("PATCH", "/api/v2/hardware/light", {"pixels": ["#ff0000"] * 12})
        ok("single LEDs refused on ESPHome", s == 501 or s == 422 or s == 400, f"{s}")
    # the look first (it lights the ring), then off if it was off: ESPHome keeps the look it had
    look = {k: before[k] for k in ("color", "brightness", "effect")}
    call("PATCH", "/api/v2/hardware/light", look, expect=200)
    wait_light(lambda x: x["on"] and x["color"] == before["color"] and abs(x["brightness"] - before["brightness"]) <= 2)
    if not before["on"]:
        call("PATCH", "/api/v2/hardware/light", {"on": False}, expect=200)
    got = wait_light(lambda x: x["on"] == before["on"] and abs(x["brightness"] - before["brightness"]) <= 2)
    ok("light put back, brightness too", bool(got) and got["light"]["on"] == before["on"] and abs(got["light"]["brightness"] - before["brightness"]) <= 2, json.dumps(got["light"]) if got else "")


def t_leds(hw):
    l = hw["leds"]
    if not l["available"] or (l["owner"] == "esphome" and not l["known"]):
        ok("LEDs known", False, json.dumps(l))
        return
    before = {"power": l["power"], "blue": l["blue"]}
    call("PATCH", "/api/v2/hardware/leds", {"blue": not before["blue"]}, expect=200)
    end = time.time() + 5
    seen = None
    while time.time() < end:
        s, cur = call("GET", "/api/v2/hardware")
        seen = cur["leds"]["blue"] if cur else None
        if seen == (not before["blue"]):
            break
        time.sleep(0.5)
    ok("blue LED switched and reported back", seen == (not before["blue"]), f"{seen}")
    call("PATCH", "/api/v2/hardware/leds", before, expect=200)
    time.sleep(1)
    s, cur = call("GET", "/api/v2/hardware")
    ok("LEDs put back", cur and cur["leds"]["blue"] == before["blue"] and cur["leds"]["power"] == before["power"])


def t_ir(ir):
    if not ir["available"]:
        print("     (no infrared here)")
        return
    s, code = call("POST", "/api/v2/ir/codes", {"name": "Test power", "device": "Test TV", "protocol": "nec", "scancode": "0x408"}, expect=201)
    ok("a code saved by protocol", bool(code) and code["scancode"] == "0x408")
    if not code:
        return
    s, js = call("POST", f"/api/v2/ir/codes/{code['id']}/send", expect=200)
    ok("the code is sent", s == 200, f"{s} {js}")
    s, js = call("POST", "/api/v2/ir/send", {"raw": [9000, 4500, 560, 560, 560], "carrier": 38000}, expect=200)
    ok("raw timings are sent", s == 200)
    s, js = call("POST", "/api/v2/ir/send", {"raw": [9000, 4500]})
    ok("an even number of timings is refused", s == 422, f"{s}")
    s, js = call("PATCH", f"/api/v2/ir/codes/{code['id']}", {"favourite": True, "name": "Renamed"}, expect=200)
    ok("a code renamed and starred", bool(js) and js["favourite"] and js["name"] == "Renamed")
    s, exp = call("GET", "/api/v2/ir/export", expect=200)
    ok("export holds the code", bool(exp) and any(c["id"] == code["id"] for c in exp["codes"]))
    call("DELETE", f"/api/v2/ir/codes/{code['id']}", expect=204)
    s, ir2 = call("GET", "/api/v2/ir", expect=200)
    ok("the code is gone", bool(ir2) and not any(c["id"] == code["id"] for c in ir2["codes"]))


def t_sound(hw):
    if not hw["buzzer"]["available"]:
        print("     (no buzzer here)")
        return
    s, js = call("POST", "/api/v2/hardware/buzzer/play", {"rtttl": "x:d=4,o=5,b=100:q"})
    ok("a bad melody is refused", s == 422, f"{s}")
    if not SOUND:
        print("     (sounds skipped; pass --sound)")
        return
    s, js = call("POST", "/api/v2/hardware/buzzer/play", {"sound": "beep"}, expect=200)
    ok("beep plays", bool(js) and js["result"] == "playing", json.dumps(js))
    s, js = call("POST", "/api/v2/hardware/buzzer/play", {"sound": "beep"}, expect=200)
    ok("the same sound at once is dropped", bool(js) and js["result"] == "dropped" and js["reason"] == "repeat", json.dumps(js))
    time.sleep(1.2)
    call("POST", "/api/v2/hardware/buzzer/stop", {"clear": True}, expect=200)


def wait_audio(pred, limit=8):
    end = time.time() + limit
    a = None
    while time.time() < end:
        s, a = call("GET", "/api/v2/audio")
        if a and pred(a):
            return a
        time.sleep(0.1)
    return a


def t_audio():
    s, system = call("GET", "/api/v2/system", expect=200)
    s, a = call("GET", "/api/v2/audio", expect=200)
    if not system or not a:
        return
    ok("the page is listed where the socket works", system["features"]["audio"] == a["available"], f"{system['features']['audio']} {a['available']}")
    if not a["available"]:
        why = "no driver in this OS" if system["family"] == "smhub" else "no socket on this model"
        s, js = call("POST", "/api/v2/audio/play", {"sound": "beep"})
        ok(f"the speaker refuses ({why})", s == 503, f"{s} {js}")
        s, js = call("POST", "/api/v2/audio/mic", {"on": True})
        ok(f"the microphone refuses ({why})", s == 503, f"{s} {js}")
        return
    s, st = call("GET", "/api/v2/settings/hardware", expect=200)
    before = st["audio"]
    s, js = call("POST", "/api/v2/audio/play", {"sound": "beep", "side": "left"})
    ok("no request can choose the left output", s in (400, 422), f"{s}")
    s, js = call("PATCH", "/api/v2/settings/hardware", {"audio": {"volume": 0}})
    ok("a volume of 0 is refused with its field", s == 422 and js["error"]["field"] == "audio.volume", f"{s} {js}")
    for gain in (24, 0):
        s, js = call("PATCH", "/api/v2/settings/hardware", {"audio": {"mic_gain": gain}})
        ok(f"a gain of {gain} dB is set and read back", s == 200 and js["audio"]["mic_gain"] == gain, f"{s} {js if s != 200 else ''}")
    s, js = call("POST", "/api/v2/audio/mic", {"on": True}, expect=200)
    a = wait_audio(lambda x: x["mic"]["level_db"] is not None or x["error"])
    ok("the microphone gives a level", bool(a) and a["mic"]["level_db"] is not None, json.dumps(a["mic"]) + f" {a['error']}" if a else "")
    s, js = call("POST", "/api/v2/audio/mic", {"on": False}, expect=200)
    ok("the microphone goes off", bool(js) and not js["mic"]["on"])
    call("PATCH", "/api/v2/settings/hardware", {"audio": {"mute": True}}, expect=200)
    s, js = call("POST", "/api/v2/audio/play", {"sound": "beep"}, expect=200)
    ok("a muted speaker plays nothing", bool(js) and js["reason"] == "muted", json.dumps(js))
    call("PATCH", "/api/v2/settings/hardware", {"audio": {"mute": False}}, expect=200)
    if SOUND:
        for sound in ("beep", "chime"):
            s, js = call("POST", "/api/v2/audio/play", {"sound": sound}, expect=200)
            ok(f"the {sound} plays", bool(js) and js["result"] in ("playing", "queued"), json.dumps(js))
        a = wait_audio(lambda x: x["playing"] is None and not x["queue"])
        ok("both played without an error", bool(a) and a["error"] is None, a and a["error"])
        call("POST", "/api/v2/audio/record", expect=200)
        a = wait_audio(lambda x: x["recording"] or x["error"], 12)
        ok("a recording of 5 s", bool(a) and bool(a["recording"]) and a["recording"]["ms"] == a["record_ms"], json.dumps(a and a["recording"]))
        s, js = call("POST", "/api/v2/audio/recording/play", expect=200)
        a = wait_audio(lambda x: x["playing"] is None and not x["queue"], 12)
        ok("the recording played", bool(a) and a["error"] is None, a and a["error"])
        s, js = call("DELETE", "/api/v2/audio/recording", expect=200)
        ok("the recording is gone", bool(js) and js["recording"] is None)
    else:
        print("     (sounds and the recording skipped; pass --sound)")
    call("PATCH", "/api/v2/settings/hardware", {"audio": before}, expect=200)
    s, st = call("GET", "/api/v2/settings/hardware", expect=200)
    ok("audio settings put back", bool(st) and st["audio"] == before)


if __name__ == "__main__":
    hw, st, ir = t_read()
    if hw and st and ir:
        for step in (lambda: t_settings(st), t_tokens, lambda: t_light(hw), lambda: t_leds(hw), lambda: t_ir(ir), lambda: t_sound(hw), t_audio):
            try:
                step()
            except Exception as e:  # noqa: BLE001 - report and go on
                ok(f"step raised {e!r}", False)
    print(f"\n{len(failures)} failed" if failures else "\nall passed")
    sys.exit(1 if failures else 0)
