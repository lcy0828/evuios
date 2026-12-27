"""Drives the daemon as the owner and as an app, from inside the car's container."""
import base64, hashlib, http.client, io, json, os, re, shutil, socket, struct, subprocess, sys, tarfile, threading, time, urllib.parse

APP, SITE = "community.lamp", "community--lamp.localhost"
NAS, NAS_SITE = "community.nas", "community--nas.localhost"
# What comes with the third app. It is an ordinary program, so it has no network but the one that EvuiOS gives it.
PROGRAM = '''#!/usr/bin/env python3
import http.server, os, socket, ssl, struct, urllib.error, urllib.parse, urllib.request


def web(url):
    trusting = urllib.request.HTTPSHandler(context=ssl._create_unverified_context())
    return urllib.request.build_opener(trusting).open(url, timeout=20).read().decode()


def raw(host, port):
    way = urllib.parse.urlparse(os.environ["ALL_PROXY"])
    s = socket.create_connection((way.hostname, way.port), 20)
    s.sendall(bytes([5, 1, 0, 5, 1, 0, 3, len(host)]) + host.encode() + struct.pack(">H", int(port)))
    f = s.makefile("rb")
    if code := f.read(12)[3]:
        return f"SOCKS {code}"
    s.sendall(b"ping")
    return f.read(4).decode()


def straight(host, port):
    return str(socket.create_connection((host, int(port)), 5))


class ForThePage(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        what, to = self.path[1:].split("?")
        try:
            said = {"web": lambda: web(to), "raw": lambda: raw(*to.split(":")), "straight": lambda: straight(*to.split(":"))}[what]()
        except urllib.error.HTTPError as e:
            said = f"{e.code} {e.read().decode()}"
        except OSError as e:
            said = str(e)
        body = f"{os.getuid()} {said}".encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


http.server.ThreadingHTTPServer(("127.0.0.1", int(os.environ["PORT"])), ForThePage).serve_forever()
'''
subprocess.run(["mkdir", "-p", "/store/local-repos", "/store/state"], check=True)
router = subprocess.run("ip route show default | cut -d' ' -f3", shell=True, capture_output=True, text=True).stdout.strip()
socket.socket(socket.AF_INET, socket.SOCK_DGRAM).sendto(b"x", (router, 9))
time.sleep(1)
real = subprocess.run(["ip", "neigh", "show", router], capture_output=True, text=True).stdout.split("lladdr ")[1].split()[0]
# Home was named here some time ago. There is no car in this test, so only the Wi-Fi can tell.
place = {"name": "", "latitude": 31.2, "longitude": 121.4, "radius_m": 200}
places = [{**place, "id": "home", "network": hashlib.sha256(real.encode()).hexdigest()[:16]}, {**place, "id": "work", "network": "0123456789abcdef"}]
open("/store/state/places.json", "w").write(json.dumps(places))
# This script stands in for the car's own browser, so the owner has named it as one.
open("/store/browsers", "w").write(os.path.realpath(sys.executable))
daemon = subprocess.Popen(["/evuios-daemon", "--bind", "0.0.0.0:49600", "--store-root", "/store", "--run-root", "/run/evuios"], stdout=open("/tmp/log", "w"), stderr=subprocess.STDOUT)
failed = 0


def http_(method, path, body=b"", host="127.0.0.1", **headers):
    c = http.client.HTTPConnection("127.0.0.1", 49600, timeout=60)
    c.request(method, path, body, {"Host": f"{host}:49600", "Sec-Fetch-Site": "same-origin", **headers})
    return c.getresponse().read()


def info(path, key, host="127.0.0.1"):
    page = http_("GET", path, host=host).decode()
    return json.loads(re.search(rf"window\.{key}=(.*?);</script>", page).group(1))


def system(method, **params):
    return json.loads(http_("POST", "/api/v2/system/call", json.dumps({"method": method, "params": params}).encode(), **{"X-EvuiOS-Owner": owner}))


def expect(what, ok, saw=""):
    global failed
    failed += not ok
    print("通过" if ok else "未通过", what, "" if ok else saw, flush=True)


for _ in range(100):
    try:
        http_("GET", "/healthz")
        break
    except OSError:
        time.sleep(0.1)
owner = info("/", "__SYS__")["owner"]
system("mode.developer", on=True)


def install(app, site, cap, files={}, **more):
    """Returns the token of an open page of it. The owner has allowed `cap` for good."""
    manifest = {"schema": "evuios-evpkg/v2", "app_id": app, "version": "1.0.0", "name": "测试", "platform": {"api": 1}, "ui": {"driving": "allowed"}, **more}
    packed = io.BytesIO()
    with tarfile.open(fileobj=packed, mode="w:gz") as t:
        for path, text in [("evpkg.json", json.dumps(manifest)), ("http/index.html", "<!doctype html><html><head></head><body></body></html>"), *files.items()]:
            entry = tarfile.TarInfo(path)
            entry.size = len(text.encode())
            t.addfile(entry, io.BytesIO(text.encode()))
    held = json.loads(http_("POST", "/api/v2/system/upload", packed.getvalue(), **{"X-EvuiOS-Owner": owner}))
    assert held.get("ok") and system("store.install", id=held["result"]["id"])["ok"], held
    assert system("app.set_grant", app_id=app, cap=cap, grant="always")["ok"]
    desk = info("/", "__SYS__")["page"]
    threading.Thread(target=http_, args=("GET", f"/api/v2/system/events?page={desk}&k={owner}"), daemon=True).start()
    page = system("shell.open", page=desk, app_id=app)["result"]["page"]
    token = info("/", "__EVUIOS__", site)["session"]
    assert system("shell.bind", page=page, session=token)["result"]["bound"]
    return token


token = install(APP, SITE, "devices", permissions={"required": [{"cap": "devices", "reason": "开灯"}]},
    devices=[{"id": "lamp", "title": "客厅灯", "find": ["_shelly._tcp"]}, {"id": "broker", "title": "消息服务器", "speaks": "tcp", "port": 1883}])
nas_token = install(NAS, NAS_SITE, "network.local", permissions={"required": [{"cap": c, "reason": "看照片"} for c in ("network", "network.local")]}, network={"domains": ["*"]})


def call(name, site=NAS_SITE, key=nas_token, /, **params):
    return json.loads(http_("POST", "/api/v2/call", json.dumps({"method": name, "params": params}).encode(), site, **{"X-EvuiOS-Session": key}))


def text(r):
    return base64.b64decode(r["result"]["body_base64"]).decode() if r["ok"] else r["error"]["code"]


def fetch(path="/", wait_s=0):
    return text(call("devices.fetch", SITE, token, id="lamp", path=path, wait_s=wait_s))


def link(address, agreed=()):
    return system("app.link_device", app_id=APP, id="lamp", address=address, agreed=list(agreed))


class Socket:
    """The page's end of a connection that stays open."""

    def __init__(self, device=None, path="", site=SITE, key=token):
        self.s = socket.create_connection(("127.0.0.1", 49600), 60)
        self.f = self.s.makefile("rb")
        to = urllib.parse.quote(base64.b64encode(json.dumps({"device": device, "url": path}).encode()))
        self.s.sendall(f"GET /api/v2/connect?s={key}&to={to} HTTP/1.1\r\nHost: {site}:49600\r\nSec-Fetch-Site: same-origin\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: MDEyMzQ1Njc4OWFiY2RlZg==\r\n\r\n".encode())
        while self.f.readline().strip():
            pass
        self.how = json.loads(self.read()[1])

    def read(self):
        kind, n = self.f.read(2)
        n = struct.unpack(">H", self.f.read(2))[0] if n == 126 else n
        data = self.f.read(n)
        return (struct.unpack(">H", data[:2])[0], data[2:].decode()) if kind & 15 == 8 and n else (kind & 15, data.decode())

    def say(self, text, kind=1):
        self.s.sendall(bytes([0x80 | kind, 0x80 | len(text)]) + bytes(4) + text.encode())
        return self.read()


time.sleep(2)
expect("车机里没有 curl 也能联网", shutil.which("curl") is None)
here = {p["id"]: p["here"] for p in system("place.list")["result"]["places"]}
expect("没有定位时靠 Wi-Fi 认出家", here == {"home": True, "work": None}, here)
found = system("app.find_devices", app_id=APP, id="lamp")
expect("自动找到设备", found.get("result", {}).get("found") == [{"name": "客厅灯", "address": "https://shelly1-ab.local", "shown": "https://shelly1-ab.local"}], found)
r = link("https://shelly1-ab.local")
doubts = r.get("result", {}).get("doubts", [])
expect("自签证书先说明，不直接连接", len(doubts) == 1 and "证书" in doubts[0] and fetch() == "device_not_linked", r)
expect("说明对不上时不算同意", link("https://shelly1-ab.local", ["别的"])["result"]["linked"] is False)
expect("同意后连接", link("https://shelly1-ab.local", doubts).get("result", {}).get("linked") is True)
expect("用名字访问到设备", fetch("/relay/0") == "shelly1-ab.local /relay/0", fetch("/relay/0"))
expect("记住了所在的网络", '"network": "' in open("/store/state/devices.json").read().replace('":"', '": "'), open("/store/state/devices.json").read())

live = Socket("lamp", "/ws")
expect("自签证书的设备也能保持连接", live.how == {} and live.say("hi") == (1, "hi"), live.how)

fetch("/new-certificate")
expect("证书换了，长连接也不再连", (e := Socket("lamp", "/ws").how).get("error", {}).get("code") == "network_failed" and "证书" in e["error"]["message"], e)
expect("证书换了就不再连接", fetch() == "network_failed", fetch())
again = link("https://shelly1-ab.local", doubts)["result"]
expect("新证书要重新确认", not again["linked"] and len(again["doubts"]) == 1 and again["doubts"] != doubts, again)

expect("按地址连接不加密的设备", link("192.168.77.20")["result"] == {"linked": True, "doubts": []})
expect("访问到设备", fetch("/x") == "192.168.77.20 /x", fetch("/x"))
expect("设备转到自己的另一页时跟着走", fetch("/to?/there") == fetch("/to?http://192.168.77.20/there") == "192.168.77.20 /there", fetch("/to?/there"))
r = call("devices.fetch", SITE, token, id="lamp", path="/to?http://shelly1-ab.local/there")
expect("转到别的地址时原样返回", r["ok"] and r["result"]["status"] == 302 and r["result"]["url"] == "/to?http://shelly1-ab.local/there", r)

# Not linked by anybody, only somewhere in the same Wi-Fi.
for url, want in [("http://192.168.77.20/x", "192.168.77.20 /x"), ("http://shelly1-ab.local/y", "shelly1-ab.local /y"), ("https://192.168.77.20/z", "192.168.77.20 /z")]:
    r = call("net.fetch", url=url)
    expect(f"局域网里的 {url}", text(r) == want and r["result"]["url"] == url, r)
r = call("net.fetch", url="http://192.168.77.20/", method="PROPFIND", body="<a/>")
expect("WebDAV 的请求方式也行", r["ok"] and r["result"]["status"] == 207 and text(r) == "<a/>", r)
r = call("net.fetch", url="http://192.168.77.20/to?http://shelly1-ab.local/there")
expect("跟着跳转走，说明最后到了哪里", text(r) == "shelly1-ab.local /there" and r["result"]["url"] == "http://shelly1-ab.local/there", r)
r = call("net.fetch", url="http://192.168.77.20/to?http://shelly1-ab.local/there", redirect="manual")
expect("不想跟着走时原样返回", r["ok"] and r["result"]["status"] == 302 and r["result"]["headers"]["location"].endswith("/there"), r)
for car in ["http://127.0.0.1:49600/healthz", "http://192.168.77.30:49600/healthz", "http://192.168.90.100/"]:
    for url in [car, f"http://192.168.77.20/to?{car}"]:
        r = call("net.fetch", url=url)
        expect(f"到不了车机自己：{url}", not r["ok"] and r["error"]["code"] == "network_blocked", r)
expect("不用选定也能保持连接", (s := Socket(None, "ws://192.168.77.20/ws", NAS_SITE, nas_token)).how == {} and s.say("d") == (1, "d"), s.how)

# The page asks the program of its app, and that one the lamp.
install("community.server", "community--server.localhost", "network.local", files={"native/run.py": PROGRAM}, native={"service": "native/run.py", "port": 8080},
    permissions={"required": [{"cap": c, "reason": "看照片"} for c in ("network", "network.local")]}, network={"domains": ["*"]})
for what, path, want in [
    ("自带的程序经 EvuiOS 连到家里的设备", "/web?http://shelly1-ab.local/a", "shelly1-ab.local /a"),
    ("加密的连接直通到设备", "/web?https://192.168.77.20/b", "192.168.77.20 /b"),
    ("不说 HTTP 的也行", "/raw?192.168.77.20:1883", "ping"),
    ("也到不了车机自己", "/web?http://192.168.77.30:49600/healthz", "403 "),
    ("用别的办法也到不了车机自己", "/raw?192.168.77.30:49600", "SOCKS 2"),
    ("不经过 EvuiOS 就没有网络", "/straight?192.168.77.20:80", "[Errno 101]"),
]:
    user, said = http_("GET", path, host="community--server.localhost").decode().split(" ", 1)
    expect(what, int(user) >= 100000 and said.startswith(want), (user, said))


def look(url):
    """What the browser gets for the address of a picture: the head, and the rest as it comes."""
    at = urllib.parse.urlparse(call("net.media_url", url=url)["result"]["url"])
    s = socket.create_connection(("127.0.0.1", 49600), 20)
    s.sendall(f"GET {at.path} HTTP/1.1\r\nHost: {at.netloc}\r\n\r\n".encode())
    f = s.makefile("rb")
    return b"".join(iter(f.readline, b"\r\n")).decode().lower(), f


head, rest = look("https://192.168.77.20/a.jpg")
expect("自签证书的图片能放进页面", " 200 " in head and "sandbox" in head and rest.read() == b"192.168.77.20 /a.jpg", head)
head, rest = look("http://192.168.77.20/cam")
got = b"".join(rest.readline() for _ in range(20))
expect("摄像头的画面边收边发", "multipart/x-mixed-replace" in head and got.count(b"picture") >= 2, (head, got))
t = time.time()
system("app.set_grant", app_id=NAS, cap="network.local", grant="deny")
rest.read()
expect("收回权限后画面马上停", time.time() - t < 3, time.time() - t)
expect("收回权限后不能再访问", text(call("net.fetch", url="http://192.168.77.20/x")) == "permission_denied")
expect("不说 HTTP 的设备按常用端口连接", system("app.link_device", app_id=APP, id="broker", address="192.168.77.20")["result"]["linked"])
ways = [Socket("lamp", "/ws"), Socket("broker")]
expect("两种设备都有回应", [ways[0].say("a"), ways[1].say("b", 2)] == [(1, "a"), (2, "b")])
# Driving away: nothing arrives any more, not even an error.
subprocess.run(["ip", "neigh", "replace", "192.168.77.20", "lladdr", "02:00:00:00:00:98", "dev", "eth0", "nud", "permanent"], check=True)
t = time.time()
r = [w.read() for w in ways]
expect("开走以后一分钟内发现断了", all(c == (4900, "连接断了") for c in r) and 15 < time.time() - t < 60, (r, time.time() - t))
subprocess.run(["ip", "neigh", "del", "192.168.77.20", "dev", "eth0"], check=True)
expect("回来以后能重新连上", Socket("lamp", "/ws").say("c") == (1, "c"))
r = link("192.168.77.30:49600")
expect("车机自己的地址不能当设备", not r["ok"] and "车机自己" in r["error"]["message"], r)

# Another Wi-Fi with the same addresses: only the router is a different one.
move = lambda mac: subprocess.run(["ip", "neigh", "replace", router, "lladdr", mac, "dev", "eth0", "nud", "permanent"], check=True)
move("02:00:00:00:00:99")
expect("换了 Wi-Fi 就停用", fetch() == "device_away", fetch())
# Just arrived: the rule fires a few seconds before the Wi-Fi is there.
threading.Timer(3, lambda: move(real)).start()
t = time.time()
r = fetch("/arrived", 30)
expect("刚到家时等连上 Wi-Fi 再发", r == "192.168.77.20 /arrived" and time.time() - t > 2.5, r)
move("02:00:00:00:00:99")
expect("等不到就说明不在家", fetch("/never", 3) == "device_away")
move(real)
expect("回到家自动恢复", fetch("/y") == "192.168.77.20 /y", fetch("/y"))
subprocess.run(["ip", "route", "del", "default"], check=True)
subprocess.run(["ip", "addr", "flush", "dev", "eth0"], check=True)
expect("没有网络时说明不在家", fetch() == "device_away", fetch())
# The car's own network is all there is: home addresses are not asked for there.
subprocess.run("ip addr add 192.168.90.100/24 dev eth0 && ip route add default via 192.168.90.1", shell=True, check=True)
expect("只剩车内网络时不外发", fetch() == "device_away", fetch())
expect("也不在车内网络里寻找设备", system("app.find_devices", app_id=APP, id="lamp")["result"]["found"] == [])
print(open("/tmp/log").read()[-3000:] if failed else "全部通过")
daemon.kill()
raise SystemExit(failed > 0)
