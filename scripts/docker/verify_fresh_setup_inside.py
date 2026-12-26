#!/usr/bin/env python3
"""Fresh-device blank-environment verification for WillDeep first-use setup.

Runs inside an isolated container with zero pre-existing config.toml and zero
provider API key environment variables:
  1. Verifies GET /api/setup initially reports ready=false.
  2. Verifies cross-site Origin: null requests are still rejected with 403.
  3. Verifies structured field errors (with no secret echo) on invalid fields.
  4. Verifies WebKit-style Origin: null + Sec-Fetch-Site: same-origin +
     X-WillDeep-Credentials: 1 saves a new HTTPS provider with custom /api/v3/
     prefix into the encrypted local vault (no plaintext key in config.toml or
     vault.enc) and flips GET /api/setup to ready=true.
  5. Verifies offline `willdeep config check` and `willdeep provider list --json`.
  6. Verifies non-/v1 prefixes (/v3/, /api/v3/, /api/paas/v4) in
     `willdeep provider add` and live connectivity against an isolated local
     mock /v3/ upstream (`GET /v3/models`, rejecting `/v3/v1/models`).
"""

import http.client
import http.server
import json
import os
import secrets
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

HOST = "127.0.0.1"


def find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind((HOST, 0))
        return s.getsockname()[1]


def clean_env(home_dir: Path, willdeep_home: Path) -> dict[str, str]:
    return {
        "HOME": str(home_dir),
        "WILLDEEP_HOME": str(willdeep_home),
        "PATH": os.environ.get("PATH", "/usr/local/bin:/usr/bin:/bin"),
        "LANG": "C.UTF-8",
        "NO_PROXY": "127.0.0.1,localhost",
        "WILLDEEP_TELEMETRY_DISABLED": "1",
        "WILLDEEP_LOCAL_DISCOVERY": "0",
    }


def request_json(
    port: int, method: str, path: str, body: dict | None = None, headers: dict | None = None
) -> tuple[int, dict | None, str]:
    conn = http.client.HTTPConnection(HOST, port, timeout=15)
    try:
        req_headers = dict(headers or {})
        payload = None
        if body is not None:
            payload = json.dumps(body).encode("utf-8")
            req_headers.setdefault("Content-Type", "application/json")
        conn.request(method, path, body=payload, headers=req_headers)
        resp = conn.getresponse()
        raw = resp.read().decode("utf-8", errors="replace")
        parsed = None
        if raw.strip():
            try:
                parsed = json.loads(raw)
            except json.JSONDecodeError:
                parsed = None
        return resp.status, parsed, raw
    finally:
        conn.close()


def wait_for_health(port: int, proc: subprocess.Popen, timeout_secs: float = 30.0) -> None:
    deadline = time.monotonic() + timeout_secs
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            out, err = proc.communicate(timeout=5)
            raise RuntimeError(f"willdeep --web exited early ({proc.returncode}): {out} {err}")
        try:
            status, body, _ = request_json(port, "GET", "/health")
            if status == 200 and isinstance(body, dict):
                return
        except OSError:
            pass
        time.sleep(0.15)
    raise RuntimeError("timed out waiting for willdeep --web /health")


def start_mock_v3_upstream(expected_key: str) -> tuple[http.server.ThreadingHTTPServer, int, list[str]]:
    seen_paths: list[str] = []

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, format: str, *args) -> None:
            return

        def _check_auth(self) -> bool:
            return self.headers.get("Authorization") == f"Bearer {expected_key}"

        def do_GET(self) -> None:
            seen_paths.append(f"GET {self.path}")
            if not self._check_auth():
                self.send_response(401)
                self.end_headers()
                self.wfile.write(b'{"error":"unauthorized"}')
                return
            if self.path == "/v3/models":
                payload = json.dumps({"data": [{"id": "mock-v3-model"}]}).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(payload)))
                self.end_headers()
                self.wfile.write(payload)
            else:
                self.send_response(404)
                self.end_headers()
                self.wfile.write(b'{"error":"unexpected path"}')

    server = http.server.ThreadingHTTPServer((HOST, 0), Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, port, seen_paths


def run_cli(bin_path: str, env: dict[str, str], cwd: Path, *args: str) -> subprocess.CompletedProcess:
    proc = subprocess.run(
        [bin_path, *args],
        env=env,
        cwd=str(cwd),
        capture_output=True,
        text=True,
        timeout=30,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"CLI command failed: {args}\nstdout:\n{proc.stdout}\nstderr:\n{proc.stderr}"
        )
    return proc


def main() -> int:
    bin_path = os.environ.get("WILLDEEP_BIN", "/opt/willdeep-bin/willdeep")
    if not os.path.isfile(bin_path) or not os.access(bin_path, os.X_OK):
        print(f"FAIL: willdeep binary not executable at {bin_path}", file=sys.stderr)
        return 1

    root = Path(tempfile.mkdtemp(prefix="wd-fresh-docker-"))
    web_proc: subprocess.Popen | None = None
    mock_server: http.server.ThreadingHTTPServer | None = None
    env: dict[str, str] = {}
    try:
        home_dir = root / "home"
        willdeep_home = home_dir / ".willdeep"
        workspace = root / "workspace"
        home_dir.mkdir(parents=True)
        workspace.mkdir(parents=True)
        env = clean_env(home_dir, willdeep_home)

        # Ensure truly blank environment: no config.toml, no vault, no provider env vars.
        assert not (willdeep_home / "config.toml").exists()
        assert not (willdeep_home / "credentials").exists()

        port = find_free_port()
        web_proc = subprocess.Popen(
            [bin_path, "--web", "--listen", f"{HOST}:{port}", "-w", str(workspace)],
            env=env,
            cwd=str(workspace),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        wait_for_health(port, web_proc)
        print("[1/6] Fresh blank Web server started on loopback")

        # 1. Initial setup status must report ready=false.
        status, setup, raw = request_json(port, "GET", "/api/setup")
        assert status == 200 and setup and setup.get("ready") is False, f"expected ready=false, got {status} {raw}"
        status, settings, raw = request_json(port, "GET", "/api/settings/providers")
        assert status == 200 and settings and settings["providers"] == [], f"expected empty providers, got {status} {raw}"
        assert settings.get("persistent_credentials") is True, f"expected encrypted vault enabled: {settings}"
        revision = settings["revision"]
        print("[2/6] Initial /api/setup reports ready=false and persistent_credentials=true")

        canary_secret = f"sk-fresh-docker-{secrets.token_hex(12)}"
        base_payload = {
            "revision": revision,
            "id": "default",
            "provider": "openai-compatible",
            "api": "chat-completions",
            "api_base": "https://ark.cn-beijing.volces.com/api/v3/",
            "api_key": canary_secret,
            "model": "doubao-seed-1.6",
            "set_default": True,
        }

        # 2. Cross-site Origin: null must still be rejected with 403.
        status, _, raw = request_json(
            port,
            "PUT",
            "/api/settings/providers",
            body=base_payload,
            headers={
                "Host": f"{HOST}:{port}",
                "Origin": "null",
                "Sec-Fetch-Site": "cross-site",
                "X-WillDeep-Credentials": "1",
            },
        )
        assert status == 403, f"expected 403 for cross-site Origin: null, got {status} {raw}"
        assert canary_secret not in raw, "secret echoed in 403 response"

        # 3. WebKit same-origin Origin: null passes origin check and returns structured field errors on bad inputs.
        webkit_headers = {
            "Host": f"{HOST}:{port}",
            "Origin": "null",
            "Sec-Fetch-Site": "same-origin",
            "X-WillDeep-Credentials": "1",
        }
        status, err_body, raw = request_json(
            port,
            "PUT",
            "/api/settings/providers",
            body={**base_payload, "api_base": "http://ark.cn-beijing.volces.com/api/v3/"},
            headers=webkit_headers,
        )
        assert status == 400 and err_body and err_body.get("field") == "api_base", (
            f"expected structured api_base error, got {status} {raw}"
        )
        assert canary_secret not in raw, "secret echoed in api_base error"

        status, err_body, raw = request_json(
            port,
            "PUT",
            "/api/settings/providers",
            body={**base_payload, "model": "   "},
            headers=webkit_headers,
        )
        assert status == 400 and err_body and err_body.get("field") == "model", (
            f"expected structured model error, got {status} {raw}"
        )
        assert canary_secret not in raw, "secret echoed in model error"
        print("[3/6] Cross-site Origin: null blocked (403) and structured field errors verified without secret echo")

        # 4. Save valid /api/v3/ provider with WebKit Origin: null + Sec-Fetch-Site: same-origin.
        status, saved, raw = request_json(
            port,
            "PUT",
            "/api/settings/providers",
            body=base_payload,
            headers=webkit_headers,
        )
        assert status == 200 and saved, f"expected 200 saving provider via WebKit headers, got {status} {raw}"
        assert canary_secret not in raw, "secret echoed in save response"
        provider_row = saved["providers"][0]
        assert provider_row["api_base"] == "https://ark.cn-beijing.volces.com/api/v3/"
        assert provider_row["credential_source"] == "vault"
        assert provider_row["api_key_configured"] is True

        config_text = (willdeep_home / "config.toml").read_text(encoding="utf-8")
        assert 'api_base = "https://ark.cn-beijing.volces.com/api/v3/"' in config_text, config_text
        assert "api_key" not in config_text, "plaintext api_key written to config.toml"
        assert canary_secret not in config_text, "secret leaked into config.toml"

        vault_path = willdeep_home / "credentials" / "vault.enc"
        assert vault_path.is_file(), "encrypted vault.enc missing"
        assert canary_secret not in vault_path.read_text(encoding="utf-8", errors="ignore"), (
            "secret stored in plaintext inside vault.enc"
        )

        # /api/setup must now report ready=true (no longer triggers first-use setup).
        status, setup_after, raw = request_json(port, "GET", "/api/setup")
        assert status == 200 and setup_after and setup_after.get("ready") is True, (
            f"expected ready=true after save, got {status} {raw}"
        )
        print("[4/6] WebKit Origin: null + /api/v3/ provider saved to encrypted vault; /api/setup is now ready=true")

        # 5. Offline config check & provider list verification.
        run_cli(bin_path, env, workspace, "config", "check")
        listed = json.loads(run_cli(bin_path, env, workspace, "provider", "list", "--json").stdout)
        default_item = next(item for item in listed if item["name"] == "default")
        assert default_item["api_base"] == "https://ark.cn-beijing.volces.com/api/v3/"
        assert default_item["credentials"] == "vault"
        print("[5/6] Offline `willdeep config check` and `willdeep provider list --json` passed")

        # 6. Non-/v1 prefix preservation in CLI + live local mock /v3/ upstream connectivity.
        mock_key = f"mock-v3-{secrets.token_hex(8)}"
        mock_server, mock_port, seen_paths = start_mock_v3_upstream(mock_key)
        run_cli(
            bin_path,
            env,
            workspace,
            "provider",
            "add",
            f"http://{HOST}:{mock_port}/v3/",
            "--name",
            "local-v3",
            "--api-key-env",
            "MOCK_V3_API_KEY",
            "--model",
            "mock-v3-model",
        )
        run_cli(
            bin_path,
            env,
            workspace,
            "provider",
            "add",
            "https://open.bigmodel.cn/api/paas/v4/",
            "--name",
            "zhipu-v4",
            "--model",
            "glm-4.5",
        )
        updated_toml = (willdeep_home / "config.toml").read_text(encoding="utf-8")
        assert f'api_base = "http://{HOST}:{mock_port}/v3"' in updated_toml, updated_toml
        assert f"/v3/v1" not in updated_toml, "spurious /v1 appended to /v3"
        assert 'api_base = "https://open.bigmodel.cn/api/paas/v4"' in updated_toml, updated_toml

        env_with_mock = {**env, "MOCK_V3_API_KEY": mock_key}
        models_out = json.loads(
            run_cli(bin_path, env_with_mock, workspace, "provider", "models", "local-v3", "--json").stdout
        )
        assert models_out["models"] == ["mock-v3-model"], models_out
        assert seen_paths == ["GET /v3/models"], f"unexpected upstream paths: {seen_paths}"
        print("[6/6] Local mock /v3/ upstream connectivity verified (GET /v3/models -> ['mock-v3-model'])")

        print("ALL FRESH-SETUP DOCKER VERIFICATION CHECKS PASSED")
        return 0
    finally:
        if mock_server is not None:
            mock_server.shutdown()
            mock_server.server_close()
        if web_proc is not None and web_proc.poll() is None:
            web_proc.terminate()
            try:
                web_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                web_proc.kill()
        if env:
            subprocess.run(
                [bin_path, "daemon", "stop"],
                env=env,
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                timeout=10,
                check=False,
            )
        shutil.rmtree(root, ignore_errors=True)


if __name__ == "__main__":
    raise SystemExit(main())
