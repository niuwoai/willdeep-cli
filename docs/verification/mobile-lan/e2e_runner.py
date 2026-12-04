#!/usr/bin/env python3
"""Loopback wire fixture: isolated Daemon, fake provider, no terminal clients."""

import base64
from datetime import datetime
import json
import os
from pathlib import Path
import queue
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time
from typing import BinaryIO
import urllib.error
import urllib.request
import uuid

HERE = Path(__file__).resolve().parent
BIN = Path(os.environ.get("WILLDEEP_BIN", HERE.parents[2] / "target/debug/willdeep")).resolve()
HOST = "127.0.0.1"
DEADLINE = 20
MODEL_TEXT = "pong-from-fake-model"


def new_id() -> str:
    return str(uuid.uuid4())


class Reader:
    def __init__(self, stream: BinaryIO) -> None:
        self.lines: queue.Queue[bytes] = queue.Queue()
        threading.Thread(target=self.read, args=(stream,), daemon=True).start()

    def read(self, stream: BinaryIO) -> None:
        for line in stream:
            self.lines.put(line)
        self.lines.put(b"")

    def next(self) -> str:
        line = self.lines.get(timeout=DEADLINE)
        if not line:
            raise EOFError("expected control line")
        return line.decode()


class Phone:
    def __init__(self, origin: str, context: ssl.SSLContext, token: str) -> None:
        self.sock = context.wrap_socket(socket.create_connection((HOST, int(origin.rsplit(":", 1)[1])), timeout=DEADLINE), server_hostname=HOST)
        self.input = self.sock.makefile("rb")
        key = base64.b64encode(os.urandom(16)).decode()
        self.sock.sendall((f"GET /mobile/ws HTTP/1.1\r\nHost: {origin.removeprefix('https://')}\r\n"
                           f"Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: {key}\r\n"
                           f"Sec-WebSocket-Version: 13\r\nAuthorization: Bearer {token}\r\n\r\n").encode())
        self.status = int(self.input.readline().split()[1])
        while self.input.readline() not in (b"\r\n", b""):
            pass

    def close(self) -> None:
        self.input.close()
        self.sock.close()

    def send(self, kind: str, payload: dict | None = None, *, sid: str | None = None, request: str | None = None) -> str:
        rid = request or new_id()
        obj = dict(id=rid, type=kind, payload=payload or {})
        if sid:
            obj["session_id"] = sid
        data = json.dumps(obj).encode()
        mask = os.urandom(4)
        hdr = bytes([0x81, 0x80 | len(data)]) if len(data) < 126 else b"\x81\xfe" + struct.pack("!H", len(data))
        self.sock.sendall(hdr + mask + bytes(b ^ mask[i % 4] for i, b in enumerate(data)))
        return rid

    def event(self, kind: str | None = None, rid: str | None = None, active: str | None = None) -> dict:
        end = time.monotonic() + DEADLINE
        while time.monotonic() < end:
            h = self.input.read(2)
            if len(h) != 2:
                raise EOFError("expected WebSocket frame")
            opcode, size = h[0] & 15, h[1] & 127
            if size == 126:
                size = struct.unpack("!H", self.input.read(2))[0]
            elif size == 127:
                size = struct.unpack("!Q", self.input.read(8))[0]
            data = self.input.read(size)
            if opcode == 8:
                return {"type":"close", "code":int.from_bytes(data[:2], "big")}
            if opcode != 1:
                continue
            frame = json.loads(data)
            if ((kind is None or frame["type"] == kind) and (rid is None or frame["id"] == rid)
                and (active is None or frame["payload"].get("active_session_id") == active)):
                return frame
        raise TimeoutError(f"missing {kind or 'event'}")

    def snapshot(self, sid: str | None = None) -> dict:
        rid = self.send("session.list")
        return self.event("state.snapshot", rid, sid)["payload"]


def https(origin: str, context: ssl.SSLContext, path: str, body: dict | None = None) -> tuple[int, dict]:
    request = urllib.request.Request(origin + path,
        data=json.dumps(body).encode() if body is not None else None,
        headers={"Content-Type":"application/json"})
    try:
        with urllib.request.urlopen(request, context=context, timeout=DEADLINE) as response:
            return response.status, json.load(response)
    except urllib.error.HTTPError as error:
        return error.code, {}


def run(tmp: Path, steps: list[str]) -> None:
    home, workspace = tmp / "home", tmp / "workspace"
    home.mkdir(mode=0o700)
    workspace.mkdir()
    # Intentionally do not inherit Provider credentials, proxy or shell overrides.
    env = {"PATH": os.defpath, "HOME": str(home), "WILLDEEP_HOME": str(home),
           "WILLDEEP_TELEMETRY_DISABLED": "1", "WILLDEEP_MODEL": "fake-model"}
    env["OPENAI_API_KEY"] = "synthetic" + "-fixture"
    procs: list[subprocess.Popen] = []
    phones: list[Phone] = []

    def passed(label: str) -> None:
        steps.append(label)
        print(f"PASS {label}", flush=True)

    def spawn(*args: str) -> subprocess.Popen:
        proc = subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env)
        procs.append(proc)
        return proc

    def cli(*args: str, body: dict | None = None) -> subprocess.CompletedProcess:
        return subprocess.run([BIN, *args], input=json.dumps(body).encode() if body is not None else b"",
            stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, env=env, timeout=DEADLINE, check=False)

    def api(operation: str, **params: object) -> dict | list:
        result = cli("api", operation, "--ndjson", "--params-file", "-", body=params)
        return json.loads(result.stdout)

    def wait_turn(sid: str, count: int) -> dict:
        end = time.monotonic() + DEADLINE
        while time.monotonic() < end:
            turns = api("turn.list", session_id=sid)["data"]
            assert len(turns) <= count
            if len(turns) == count and turns[-1]["status"] == "completed":
                return turns[-1]
            time.sleep(0.15)
        raise TimeoutError("fixture Turn did not complete")

    try:
        assert cli("mobile-lan", "--bind", HOST + ":0").returncode != 0
        assert "stopped" in cli("daemon", "status").stdout.decode()
        passed("unavailable Daemon stays stopped")
        model = spawn(sys.executable, "-I", str(HERE / "fake_model.py"), "0")
        port = int(Reader(model.stdout).next().split()[-1])
        env["WILLDEEP_API_BASE"] = f"http://{HOST}:{port}/v1"
        assert cli("daemon", "start").returncode == 0
        status = cli("daemon", "status").stdout
        daemon_pid = status.split(b"pid=")[1].split()[0]
        registered = api("workspace.register", root=str(workspace), name="Fixture")
        wid = registered["data"]["id"]
        assert api("session.create_registered", id=new_id(), workspace_id=new_id())["error"]["code"] == "not_found"
        assert len(api("workspace.list")["data"]) == 1
        passed("registered workspace only; no terminal frontend")

        gateway = spawn(str(BIN), "mobile-lan", "--bind", HOST + ":0")
        lines = Reader(gateway.stdout)
        ready = json.loads(lines.next())
        origin = ready["base_url"]
        assert ready["type"] == "ready" and not origin.endswith(":0")

        def admin(action: str, **fields: object) -> dict:
            rid = new_id().upper()  # Foundation UUIDs preserve uppercase on the management pipe.
            gateway.stdin.write((json.dumps(dict(id=rid, action=action, **fields)) + "\n").encode())
            gateway.stdin.flush()
            response = json.loads(lines.next())
            assert response["id"] == rid, "management identity mismatch"
            assert response["ok"], response.get("error")
            return response["data"]

        def pair(name: str) -> tuple[str, str, ssl.SSLContext]:
            pairing = admin("pair")
            assert pairing["base_url"] == origin and pairing["desktop_name"] == "MuseTerm"
            der = base64.b64decode(pairing["certificate_der"])
            tls = ssl.create_default_context(cadata=ssl.DER_cert_to_PEM_cert(der))
            code, health = https(origin, tls, "/mobile/health")
            assert code == 200 and health["pairing_allowed"] is True
            body = {"pairing_token":pairing["pairing_token"], "device_name":name}
            code, claim = https(origin, tls, "/mobile/pair/claim", body)
            assert code == 200 and https(origin, tls, "/mobile/pair/claim", body)[0] == 401
            return claim["device_id"], claim["device_token"], tls

        def connect(token: str, tls: ssl.SSLContext, expected: int = 101) -> Phone:
            phone = Phone(origin, tls, token)
            phones.append(phone)
            assert phone.status == expected
            return phone

        assert admin("workspaces")["workspaces"] == [{"id":wid,"name":"Fixture"}]
        sid = admin("create", workspace_id=wid)["session_id"]
        assert admin("sessions")["sessions"][0]["id"] == sid
        before_issue = int(time.time())
        old_pairing = admin("pair")
        after_issue = int(time.time())
        expiry = int(datetime.fromisoformat(old_pairing["expires_at"].replace("Z", "+00:00")).timestamp())
        assert before_issue + 300 <= expiry <= after_issue + 300
        old_der = base64.b64decode(old_pairing["certificate_der"])
        old_context = ssl.create_default_context(cadata=ssl.DER_cert_to_PEM_cert(old_der))
        admin("pair")
        assert https(origin, old_context, "/mobile/pair/claim", {
            "pairing_token": old_pairing["pairing_token"], "device_name": "Replaced code",
        })[0] == 401
        passed("five-minute deadline and old code rejected after explicit refresh")
        device, bearer, context = pair("First")
        other, other_bearer, other_context = pair("Second")
        phone = connect(bearer, context)
        unrelated = connect(other_bearer, other_context)
        assert not phone.snapshot()["sessions"] and not unrelated.snapshot()["sessions"]
        passed("pinned TLS, ephemeral port, one-time pairing and isolated devices")

        admin("grant", device_id=device, session_id=sid, send=False)
        read_only = phone.snapshot(sid)
        assert len(read_only["sessions"]) == 1 and not read_only["can_send"]
        denied = phone.send("message.send", {"text":"read-only attempt"}, sid=sid)
        assert phone.event("error", denied)["payload"]["message"] == "send_not_authorized"
        assert not unrelated.snapshot()["sessions"]
        admin("grant", device_id=device, session_id=sid, send=True)
        first_text = "  你好，第一次从手机发消息\n\n  第二行\n"
        msg = phone.send("message.send", {"text":first_text}, sid=sid)
        phone.close()  # Intentionally drop the response; only query the receipt after reconnect.
        wait_turn(sid, 1)
        phone = connect(bearer, context)
        rid = phone.send("request.status", {"request_id":msg}, sid=sid)
        assert phone.event("request.status", rid)["payload"]["status"] == "accepted"
        resume = phone.snapshot(sid)
        assert [m["content"] for m in resume["messages"]] == [first_text, MODEL_TEXT]
        assert len(api("turn.list", session_id=sid)["data"]) == 1
        passed("desktop-created session: first mobile message, lost ACK, no resend, UTF-8 unchanged")

        denied = phone.send("session.create")
        assert phone.event("ack", denied)["payload"]["status"] == "rejected"
        admin("grant_create", device_id=device, workspace_id=wid)
        assert phone.snapshot(sid)["can_create"] and not unrelated.snapshot()["can_create"]
        invalid = phone.send("session.create", {"workspace_id":new_id()})
        assert phone.event("ack", invalid)["payload"]["status"] == "rejected"
        first = phone.send("session.create")
        created = phone.event("ack", first)["payload"]
        assert created["status"] == "accepted"
        sid1 = created["session_id"]
        assert not phone.snapshot(sid1)["can_send"] and not api("turn.list", session_id=sid1)["data"]
        second = phone.send("session.create")
        phone.close()  # Lose the second ACK; no create is sent after reconnect.
        end = time.monotonic() + DEADLINE
        while len(api("session.list")["data"]) != 3:
            if time.monotonic() >= end:
                raise TimeoutError("second session not observed on host")
            time.sleep(0.15)
        phone = connect(bearer, context)
        check = phone.send("request.status", {"request_id":second,"operation":"session.create"})
        reconciled = phone.event("request.status", check)["payload"]
        sid2 = reconciled["session_id"]
        assert sid1 != sid2 and reconciled["status"] == "accepted"
        assert {item["id"] for item in phone.snapshot(sid2)["sessions"]} == {sid,sid1,sid2}
        assert not api("turn.list", session_id=sid2)["data"]
        passed("two mobile-created sessions, no automatic submission or duplicate creation")

        for session, text in [(sid1,"第一个聊天"),(sid2,"第二个聊天")]:
            admin("grant", device_id=device, session_id=session, send=True)
            selected = phone.send("session.select", sid=session)
            assert phone.event("ack", selected)["session_id"] == session
            rid = phone.send("message.send", {"text":text}, sid=session)
            assert phone.event("ack", rid)["payload"]["status"] == "accepted"
            wait_turn(session, 1)
            assert [m["content"] for m in phone.snapshot(session)["messages"]] == [text, MODEL_TEXT]
        phone.close()
        phone = connect(bearer, context)
        assert phone.snapshot()["active_session_id"] == sid2
        passed("independent histories and same selected session after reconnect")

        admin("unshare", device_id=device, session_id=sid2)
        fallback = phone.snapshot()["active_session_id"]
        assert fallback in (sid, sid1)
        admin("grant", device_id=device, session_id=sid2, send=True)
        phone.close()
        phone = connect(bearer, context)
        assert phone.snapshot()["active_session_id"] == fallback
        selected = phone.send("session.select", sid=sid2)
        assert phone.event("ack", selected)["session_id"] == sid2
        passed("reconnect retains the automatic fallback even after the old session is shared again")

        admin("revoke_create", device_id=device)
        fresh = phone.send("session.create")
        assert phone.event("ack", fresh)["payload"]["status"] == "rejected"
        assert len(api("session.list")["data"]) == 3 and len(phone.snapshot(sid2)["sessions"]) == 3
        admin("unshare", device_id=device, session_id=sid1)
        bad = phone.send("session.select", sid=sid1)
        assert phone.event("error", bad)["payload"]["message"] == "unknown_session"
        admin("grant_create", device_id=device, workspace_id=wid)
        replay = phone.send("session.create", request=first)
        assert phone.event("ack", replay)["payload"]["status"] == "rejected"
        query = phone.send("request.status", {"request_id":first,"operation":"session.create"})
        assert phone.event("request.status", query)["payload"]["status"] == "rejected"
        assert len(api("session.list")["data"]) == 3
        unsupported = phone.send("tool.decide", {"approve":True}, sid=sid2)
        assert phone.event("error", unsupported)["payload"]["message"] == "unsupported_command"
        admin("revoke", device_id=device)
        assert phone.event("close")["code"] == 1008
        connect(bearer, context, 401)
        assert unrelated.snapshot()["sessions"] == []
        assert daemon_pid == cli("daemon", "status").stdout.split(b"pid=")[1].split()[0]
        passed("create and session revocation, device disconnect, approvals stay on Mac")

        removed_workspace = tmp / "removed-workspace"
        removed_workspace.mkdir()
        removed = api("workspace.register", root=str(removed_workspace), name="Removed")
        removed_id = removed["data"]["id"]
        admin("grant_create", device_id=other, workspace_id=removed_id)
        assert api("workspace.remove", id=removed_id)["status"] == "ok"
        denied = unrelated.send("session.create")
        assert unrelated.event("ack", denied)["payload"]["status"] == "rejected"
        check = unrelated.send("request.status", {"request_id":denied,"operation":"session.create"})
        assert unrelated.event("request.status", check)["payload"]["status"] == "rejected"
        assert len(api("session.list")["data"]) == 3
        passed("removed workspace creates a terminal rejection without creating or sharing a session")
        admin("stop")
        assert gateway.wait(timeout=DEADLINE) == 0
        assert "running" in cli("daemon", "status").stdout.decode()
        passed("gateway shutdown leaves original Daemon alive")
    finally:
        for phone in phones:
            phone.close()
        cli("daemon", "stop")
        for proc in reversed(procs):
            if proc.poll() is None:
                proc.terminate()
                proc.wait(timeout=DEADLINE)


def main() -> None:
    steps: list[str] = []
    with tempfile.TemporaryDirectory(prefix="lan-chat-test-") as tmp:
        run(Path(tmp), steps)
    report = {"ok":True,"scope":"isolated Runtime + loopback HTTPS/WSS wire fixture, no terminal frontend or Android app","checks":steps}
    if report_dir := os.environ.get("LAN_TEST_REPORT_DIR"):
        output = Path(report_dir)
        (output / "e2e-result.json").write_text(json.dumps(report, indent=2) + "\n")
        (output / "e2e-result.md").write_text("# Loopback LAN chat verification\n\n" + report["scope"] + "\n\n" + "\n".join(f"- PASS {step}" for step in steps) + "\n")
    print(json.dumps(report))


if __name__ == "__main__":
    main()
