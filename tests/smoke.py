"""Starts the finished program on this machine and uses it like a person would: python tests/smoke.py <rustshelf>
Needs ffmpeg. Runs on Linux and Windows, and is what every release has to pass."""
import json, os, pathlib, shutil, subprocess as sp, sys, tempfile, time, urllib.error, urllib.request as rq, zipfile

EXE = str(pathlib.Path(sys.argv[1]).resolve()); WIN = os.name == "nt"; PORT = 13499; BASE = f"http://127.0.0.1:{PORT}"
top = pathlib.Path(tempfile.mkdtemp(prefix="rustshelf test ")); data, lib = top / "data é", top / "Böcker"; bad = 0
web = rq.build_opener(rq.ProxyHandler({}))

def ok(name, good, seen=""):
    global bad; bad += not good; print("ok  " if good else "FAIL", name, "" if good else str(seen)[:600], flush=True)
def call(path, body=None, token="", method=None, head={}, raw=False):
    h = {"content-type": "application/json", **({"authorization": "Bearer " + token} if token else {}), **head}
    q = rq.Request(BASE + path, method=method, headers=h, data=json.dumps(body).encode() if body is not None else None)
    try: r = web.open(q, timeout=90); code, d = r.status, r.read()
    except urllib.error.HTTPError as e: code, d = e.code, e.read()
    if raw: return code, d
    try: return code, json.loads(d)
    except ValueError: return code, d.decode(errors="replace")
def start(*more):
    log = open(top / "log.txt", "a"); p = sp.Popen([EXE, "--data", str(data), "--port", str(PORT), "--host", "127.0.0.1", *more], stdout=log, stderr=sp.STDOUT)
    for _ in range(100):
        time.sleep(.2)
        try: call("/ping"); return p
        except OSError: assert p.poll() is None, (top / "log.txt").read_text(errors="replace")
    raise SystemExit("It didn't start")
def finish(p):
    r = sp.run([EXE, "stop", "--data", str(data)], capture_output=True, text=True, timeout=60)
    if p: p.wait(20)
    return r.returncode == 0 and not (data / "stop").exists()
def until(f, secs=60):
    end = time.time() + secs
    while time.time() < end:
        if v := f(): return v
        time.sleep(.4)
def sound(to, secs, freq=300, *more): to.parent.mkdir(parents=True, exist_ok=True); sp.run(["ffmpeg", "-loglevel", "error", "-y", "-f", "lavfi", "-i", f"sine=frequency={freq}:duration={secs}", "-ac", "1", "-b:a", "48k", *more, str(to)], check=True)
def sign_in(name="ann", pw="long enough 1"): return call("/login", {"username": name, "password": pw}, head={"x-return-tokens": "true"})[1]["user"]["accessToken"]

p = None
try:
    sound(lib / "Ann Óne" / "First Book" / "01 it's one.mp3", 40, 300, "-metadata", "album=First Book"); sound(lib / "Ann Óne" / "First Book" / "02.mp3", 30, 500)
    sound(lib / "Bo Two" / "Second Book" / "book.m4b", 50, 400, "-c:a", "aac")
    e = lib / "Cy Three" / "Third Book"; e.mkdir(parents=True)
    with zipfile.ZipFile(e / "b.cbz", "w") as z: z.writestr("p1.png", b"\x89PNG\r\n\x1a\n" + b"0" * 50); z.writestr("..\\..\\evil.png", b"x")
    p = start(); call("/init", {"newRoot": {"username": "ann", "password": "long enough 1"}}); t = sign_in(); ok("starts, first account, sign in", len(t) > 50)
    c, d = call("/", raw=True); ok("web page", c == 200 and b"rustshelf" in d)
    c, d = call("/api/filesystem", token=t); ok("folder picker", c == 200 and len(d["directories"]) > 0, d); c, d = call("/api/filesystem?path=" + rq.quote(str(top)), token=t); ok("folder picker inside a folder", c == 200 and {"Böcker"} <= {x["dirname"] for x in d["directories"]} and "\\" not in d["directories"][0]["path"], d)
    ok("a library can't hold the database", call("/api/libraries", {"name": "x", "mediaType": "book", "folders": [{"fullPath": str(top)}]}, t)[0] >= 400)
    c, d = call("/api/libraries", {"name": "Books", "mediaType": "book", "folders": [{"fullPath": str(lib)}]}, t); L = d["id"]; ok("library", c == 200 and "\\" not in d["folders"][0]["fullPath"], d); call(f"/api/libraries/{L}/scan", {}, t)
    items = lambda: {i["relPath"]: i["id"] for i in call(f"/api/libraries/{L}/items?limit=0", token=t)[1]["results"]}
    until(lambda: len(items()) == 3); I = items(); ok("scan finds all three", set(I) == {"Ann Óne/First Book", "Bo Two/Second Book", "Cy Three/Third Book"}, I)
    one, two, three = (next(v for k, v in I.items() if w in k) for w in ("First", "Second", "Third")); m = call(f"/api/items/{one}?expanded=1", token=t)[1]["media"]; ok("reads the audio", 69 < m["duration"] < 72 and len(m["tracks"]) == 2, m.get("duration"))
    s = call(f"/api/items/{one}/play", {"supportedMimeTypes": ["audio/mpeg"], "mediaPlayer": "html5"}, t)[1]; c, d = call(s["audioTracks"][1]["contentUrl"], token=t, head={"range": "bytes=100-199"}, raw=True); ok("plays from the middle", c == 206 and len(d) == 100, c); call(f"/api/session/{s['id']}/sync", {"currentTime": 25, "timeListened": 5, "duration": 70}, t); call(f"/api/session/{s['id']}/close", {}, t); ok("keeps the place", call("/api/me/progress/" + one, token=t)[1]["currentTime"] == 25)
    s = call(f"/api/items/{one}/play", {"forceTranscode": True, "supportedMimeTypes": []}, t)[1]; u = s["audioTracks"][0]["contentUrl"]; c, d = call(u, token=t, raw=True); g = [x for x in d.decode(errors="replace").splitlines() if x and x[0] != "#"] if c == 200 else []; c2, d2 = call(u.rsplit("/", 1)[0] + "/" + g[-1].split("/")[-1], token=t, raw=True) if g else (0, b""); ok("converts, also the last part", c2 == 200 and len(d2) > 500, (c, c2, len(d2))); call(f"/api/session/{s['id']}/close", {}, t)
    c, d = call(f"/api/rs/read/{three}", token=t); ok("reads a comic", c == 200 and "p1.png" in d["pages"], d); ok("nothing outside the ebook", all(call(f"/api/rs/read/{three}/file/{x}", token=t)[0] == 404 for x in ("..%5C..%5C..%5Cwin.ini", "C:/Windows/win.ini", "C:%5CWindows%5Cwin.ini", "../../etc/passwd")))
    for x in ("/web/..%5C..%5CCargo.toml", "/web/fonts/..%5C..%5Capp.js", "/web/icons/C:%5CWindows%5Cwin.ini", "/hls/..%5C..%5C/output.m3u8"): ok("no way out: " + x, call(x)[0] in (401, 403, 404))
    # moving a folder keeps the book and the place in it
    (lib / "Ann Óne" / "First Book").rename(lib / "Ann Óne" / "First Book, moved"); call(f"/api/libraries/{L}/scan", {}, t); until(lambda: any("moved" in k for k in items())); I = items(); ok("a moved book stays the same book", I.get("Ann Óne/First Book, moved") == one and len(I) == 3, I)
    # writing: upload, tags, one m4b, delete
    def upload(folder, title, name, blob):
        b = b"".join(f'--xx\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode() for k, v in {"title": title, "author": "Up", "library": L, "folder": folder}.items()) + f'--xx\r\nContent-Disposition: form-data; name="0"; filename="{name}"\r\n\r\n'.encode() + blob + b"\r\n--xx--\r\n"
        try: return web.open(rq.Request(BASE + "/api/upload", data=b, headers={"authorization": "Bearer " + t, "content-type": "multipart/form-data; boundary=xx"}), timeout=60).status
        except urllib.error.HTTPError as e: return e.code
    F = call(f"/api/libraries/{L}", token=t)[1]["folders"][0]["id"]; blob = next((lib / "Ann Óne").glob("*/02.mp3")).read_bytes(); ok("upload", upload(F, "Sent: over?", "a.mp3", blob) == 200 and len(list((lib / "Up").glob("*/a.mp3"))) == 1, list(lib.rglob("*"))); r = [upload(F, "Bad", n, blob) for n in ("CON.mp3", "..\\..\\out.mp3", "a.mp3:hidden")]; ok("bad names stay inside", not (top / "out.mp3").exists() and not (lib.parent / "out.mp3").exists() and r[0] >= 400, r)
    ok("a big upload", upload(F, "Big", "b.mp3", blob + bytes(12 << 20)) == 200); shutil.rmtree(lib / "Up" / "Big", ignore_errors=True)
    idle = lambda: until(lambda: not call("/api/tasks", token=t)[1]["tasks"], 120)
    call(f"/api/items/{two}/media", {"metadata": {"title": "Second; a = new # name"}}, t, "PATCH"); c, d = call(f"/api/tools/item/{two}/embed-metadata?forceEmbedChapters=1&backup=1", {}, t); time.sleep(1); idle(); f = next(lib.rglob("book.m4b")); g = json.loads(sp.run(["ffprobe", "-v", "error", "-show_format", "-of", "json", str(f)], capture_output=True).stdout)["format"]["tags"]; ok("writes tags into the file", c == 200 and g.get("title") == "Second; a = new # name", (c, d, g))
    c, d = call(f"/api/tools/item/{one}/encode-m4b", {}, t); time.sleep(1); idle(); v = call(f"/api/items/{one}?expanded=1", token=t)[1]["media"]["tracks"]; ok("joins a book into one M4B", c == 200 and len(v) == 1 and v[0]["metadata"]["ext"] == ".m4b", (c, d, [x["metadata"]["filename"] for x in v]))
    ok("still plays after that", call(v[0]["contentUrl"], token=t, head={"range": "bytes=0-9"}, raw=True)[0] == 206); ok("deletes a book and its files", call(f"/api/items/{three}?hard=1", token=t, method="DELETE")[0] == 200 and not (e / "b.cbz").exists())
    # backups, plain and protected
    copies = top / "second"; copies.mkdir(); ok("folder for second copies", call("/api/rs/settings", {"copyTo": str(copies)}, t, "PATCH")[0] == 200); call("/api/rs/backup-password", {"password": "backup words"}, t); c, d = call("/api/backups", {}, t); b = d["backups"][-1]; ok("protected backup and its copy", c == 200 and b["filename"].endswith(".rustshelf") and len(list(copies.iterdir())) == 1, d)
    y = time.strftime("%Y"); c, d = call("/api/me/stats/year/" + y, token=t); ok("year in review", c == 200 and d["totalListeningSessions"] >= 0 and "topAuthors" in d, d); c, d = call("/api/stats/year/" + y, token=t); ok("the server's year", c == 200 and d["numBooksAdded"] > 0, d); ok("no such year", call("/api/me/stats/year/12", token=t)[0] == 400)
    call("/api/me/progress/" + two, {"currentTime": 9, "duration": 50}, t, "PATCH"); c, d = call(f"/api/rs/backups/{b['id']}/restore", {}, t); ok("restores while running", c == 200, d); t = sign_in(); ok("back to how it was", call("/api/me/progress/" + two, token=t)[0] == 404 and call("/api/me/progress/" + one, token=t)[0] == 200)
    c, d = call(f"/api/items/{two}/play", {"supportedMimeTypes": ["audio/mp4", "audio/mpeg"]}, t); ok("plays after a restore", c == 200)
    ok("stop command", finish(p)); p = start(); t = sign_in(); ok("all there after a restart", len(items()) >= 2)
    r = sp.run([EXE, "--data", str(top / "other"), "--port", str(PORT), "--host", "127.0.0.1"], capture_output=True, text=True, timeout=30); ok("a port in use is explained", r.returncode == 1 and "Can't listen" in r.stderr, r)
    ok("stops again", finish(p)); p = None
    if WIN:
        r = sp.run([EXE, "--background", "--data", str(data), "--port", str(PORT), "--host", "127.0.0.1"], stdout=sp.DEVNULL, stderr=sp.DEVNULL, timeout=40); ok("runs in the background", r.returncode == 0 and call("/ping")[0] == 200 and "is ready" in (data / "rustshelf.log").read_text(errors="replace")); ok("without opening a browser", "Keep this window" not in (data / "rustshelf.log").read_text(errors="replace")); ok("and stops", finish(None))
        import winreg
        key = lambda: winreg.QueryValueEx(winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Microsoft\Windows\CurrentVersion\Run"), "rustshelf")[0]
        sp.run([EXE, "autostart", "on", "--data", str(data), "--port", str(PORT)], check=True); line = key(); ok("starts at sign-in", line.startswith(f'"{EXE}" --background --data "') and str(data) in line, line); sp.Popen(line).wait(40); ok("that line works", call("/ping")[0] == 200); finish(None); sp.run([EXE, "autostart", "off"], check=True)
        try: key(); ok("and can be turned off", False)
        except FileNotFoundError: ok("and can be turned off", True)
        env = {**os.environ, "LOCALAPPDATA": str(top / "appdata")}; q = sp.Popen([EXE, "--port", str(PORT), "--host", "127.0.0.1"], env=env, cwd=str(top), stdout=sp.DEVNULL); until(lambda: (top / "appdata" / "rustshelf" / "library.db").exists(), 20); ok("keeps its files in the person's own folder", (top / "appdata" / "rustshelf" / "library.db").exists()); q.kill(); q.wait()
finally:
    if p and p.poll() is None: p.kill(); p.wait()
    if bad: print((top / "log.txt").read_text(errors="replace")[-3000:])
    shutil.rmtree(top, ignore_errors=True)
print("failed:", bad); sys.exit(bool(bad))
