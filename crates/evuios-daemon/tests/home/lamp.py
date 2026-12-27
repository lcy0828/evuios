"""A lamp: answers on 80 and 443 and to multicast DNS questions, one record at a time like real ones do."""
import base64, hashlib, http.server, socket, ssl, struct, subprocess, threading, time

IP, HOST, SERVICE = "192.168.77.20", "shelly1-ab.local", "_shelly._tcp.local"
INSTANCE = ["客厅灯", "_shelly", "_tcp", "local"]


def name(labels):
    return b"".join(bytes([len(l.encode())]) + l.encode() for l in labels) + b"\0"


def record(owner, kind, data):
    return name(owner) + struct.pack(">HHIH", kind, 0x8001, 120, len(data)) + data


RECORDS = {
    (SERVICE, 12): record(SERVICE.split("."), 12, name(INSTANCE)),
    (".".join(INSTANCE), 33): record(INSTANCE, 33, struct.pack(">HHH", 0, 0, 443) + name(HOST.split("."))),
    (HOST, 1): record(HOST.split("."), 1, socket.inet_aton(IP)),
}


def announce():
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    s.bind(("", 5353))
    s.setsockopt(socket.IPPROTO_IP, socket.IP_ADD_MEMBERSHIP, socket.inet_aton("224.0.0.251") + socket.inet_aton(IP))
    while True:
        p, sender = s.recvfrom(9000)
        at = 12
        for _ in range(struct.unpack(">H", p[4:6])[0]):
            labels = []
            while p[at]:
                labels.append(p[at + 1 : at + 1 + p[at]].decode())
                at += 1 + p[at]
            kind = struct.unpack(">H", p[at + 1 : at + 3])[0]
            at += 5
            if r := RECORDS.get((".".join(labels), kind)):
                s.sendto(struct.pack(">HHHHHH", 0, 0x8400, 0, 1, 0, 0) + r, sender)


def chat(s, read):
    """Repeats short text messages of a WebSocket client."""
    while len(head := read(2)) == 2:
        n = head[1] & 127
        key, data = read(4), read(n)
        text = bytes(b ^ key[i % 4] for i, b in enumerate(data))
        kind = {8: 0x88, 9: 0x8A}.get(head[0] & 15, head[0])
        s.sendall(bytes([kind, n]) + text)
        if kind == 0x88:
            return


def repeat():
    """Something that does not speak HTTP."""
    l = socket.create_server(("", 1883))
    while True:
        s, _ = l.accept()
        threading.Thread(target=lambda s=s: [s.sendall(b) for b in iter(lambda: s.recv(4096), b"")], daemon=True).start()


class Lamp(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if key := self.headers["Sec-WebSocket-Key"]:
            accept = base64.b64encode(hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()).decode()
            self.connection.sendall(f"HTTP/1.1 101 x\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n".encode())
            self.close_connection = True
            return chat(self.connection, self.rfile.read)
        if self.path.startswith("/to?"):
            self.send_response(302)
            self.send_header("Location", self.path[4:])
            self.send_header("Content-Length", "0")
            return self.end_headers()
        if self.path == "/cam":
            self.send_response(200)
            self.send_header("Content-Type", "multipart/x-mixed-replace; boundary=f")
            self.end_headers()
            self.close_connection = True
            while True:
                self.wfile.write(b"--f\r\nContent-Type: image/jpeg\r\n\r\npicture\r\n")
                time.sleep(0.2)
        if self.path == "/new-certificate":
            subprocess.run("openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 30 -subj /CN=lamp -keyout /tmp/k -out /tmp/c", shell=True, stderr=subprocess.DEVNULL)
            context.load_cert_chain("/tmp/c", "/tmp/k")
        body = f"{self.headers['Host']} {self.path}".encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_PROPFIND(self):
        body = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.send_response(207)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
context.maximum_version = ssl.TLSVersion.TLSv1_2
context.load_cert_chain("/tmp/c", "/tmp/k")
threading.Thread(target=announce, daemon=True).start()
threading.Thread(target=repeat, daemon=True).start()
plain = http.server.ThreadingHTTPServer(("", 80), Lamp)
threading.Thread(target=plain.serve_forever, daemon=True).start()
secure = http.server.ThreadingHTTPServer(("", 443), Lamp)
secure.socket = context.wrap_socket(secure.socket, server_side=True)
secure.serve_forever()
