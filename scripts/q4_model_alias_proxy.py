#!/usr/bin/env python3
"""Expose a 96K context alias for the single q4 basalt engine.

The engine has one ``max-context`` (196608).  This shim sits between nginx and
the Go compatibility proxy and advertises two model names:

* ``Qwen4-35B-A3B-Q4``      - the engine's full 196608-token window
* ``Qwen4-35B-A3B-Q4-96K``  - a 98304-token window enforced here

Requests for the 96K name are rewritten to the full name after the rendered
prompt (and the requested output) are checked against 98304 tokens.  Counting
uses the engine's own ``/apply-template`` + ``/tokenize`` (OpenAI chat) or
``/v1/messages/count_tokens`` (Anthropic messages), so no tokenizer is
duplicated here.  Both names reach the same engine and the same two slots:
the alias constrains the window, it does not add concurrency.
"""

from __future__ import annotations

import copy
import http.client
import json
import logging
import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

LISTEN = ("127.0.0.1", 11438)
UPSTREAM = ("127.0.0.1", 11437)  # Go compatibility proxy -> basalt :11436
ENGINE = ("127.0.0.1", 11436)  # basalt, for token counting only

FULL_MODEL = os.environ.get("Q4_FULL_MODEL", "Qwen4-35B-A3B-Q4")
SMALL_MODEL = os.environ.get("Q4_SMALL_MODEL", "Qwen4-35B-A3B-Q4-96K")
FULL_CTX = int(os.environ.get("Q4_FULL_CTX", "196608"))
SMALL_CTX = int(os.environ.get("Q4_SMALL_CTX", "98304"))

# The raw-text fallbacks (completions, responses) cannot render the chat
# template here, so leave room for it.  Images carry tokens the rendered
# prompt text does not show; this is deliberately conservative.
RAW_MARGIN = 1024
IMAGE_ALLOWANCE = 8192

MAX_BODY = 16 * 1024 * 1024  # nginx client_max_body_size
UPSTREAM_TIMEOUT = 900
COUNT_TIMEOUT = 60

HOP_BY_HOP = {
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
}
ROUTES = {
    "/v1/models",
    "/v1/chat/completions",
    "/v1/completions",
    "/v1/responses",
    "/v1/messages",
    "/health",
}

log = logging.getLogger("q4-model-alias")


class CountError(Exception):
    """The engine could not count a prompt; the request must not be guessed at."""


def upstream_headers(headers: Any) -> dict[str, str]:
    out: dict[str, str] = {}
    for name, value in headers.items():
        lower = name.lower()
        if lower in HOP_BY_HOP or lower in ("host", "content-length", "accept-encoding"):
            continue
        out[name] = value
    return out


def post_json(
    authority: tuple[str, int],
    path: str,
    payload: dict[str, Any],
    headers: Any,
    timeout: int = COUNT_TIMEOUT,
) -> tuple[int, Any]:
    body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
    request_headers = {"Content-Type": "application/json", "Accept": "application/json"}
    auth = headers.get("Authorization")
    if auth:
        request_headers["Authorization"] = auth
    api_key = headers.get("x-api-key")
    if api_key:
        request_headers["x-api-key"] = api_key
    conn = http.client.HTTPConnection(*authority, timeout=timeout)
    try:
        conn.request("POST", path, body=body, headers=request_headers)
        response = conn.getresponse()
        raw = response.read()
        if response.status != 200:
            return response.status, raw
        return response.status, json.loads(raw)
    finally:
        conn.close()


def text_parts(value: Any) -> list[str]:
    """Every text fragment in an OpenAI/Anthropic content value."""
    if isinstance(value, str):
        return [value]
    if isinstance(value, list):
        out: list[str] = []
        for item in value:
            out.extend(text_parts(item))
        return out
    if isinstance(value, dict):
        out = []
        if isinstance(value.get("text"), str):
            out.append(value["text"])
        if isinstance(value.get("content"), (str, list)):
            out.extend(text_parts(value["content"]))
        return out
    return []


def chat_text(body: dict[str, Any]) -> str:
    parts: list[str] = []
    system = body.get("system")
    if isinstance(system, (str, list)):
        parts.extend(text_parts(system))
    messages = body.get("messages")
    if isinstance(messages, list):
        for message in messages:
            if isinstance(message, dict):
                parts.extend(text_parts(message.get("content")))
    return "\n".join(parts)


def responses_text(body: dict[str, Any]) -> str:
    parts: list[str] = []
    instructions = body.get("instructions")
    if isinstance(instructions, (str, list)):
        parts.extend(text_parts(instructions))
    value = body.get("input")
    if isinstance(value, str):
        parts.append(value)
    elif isinstance(value, list):
        for item in value:
            parts.extend(text_parts(item))
    return "\n".join(parts)


def count_images(value: Any) -> int:
    """Image blocks anywhere in a request body."""
    if isinstance(value, dict):
        count = 1 if value.get("type") in ("image_url", "input_image", "image") else 0
        return count + sum(count_images(item) for item in value.values())
    if isinstance(value, list):
        return sum(count_images(item) for item in value)
    return 0


def tokenize_text(text: str, headers: Any) -> int:
    status, payload = post_json(ENGINE, "/tokenize", {"content": text}, headers)
    if status != 200:
        raise CountError(f"/tokenize -> {status}")
    tokens = payload.get("tokens") if isinstance(payload, dict) else None
    if not isinstance(tokens, list):
        raise CountError("/tokenize returned no token list")
    return len(tokens)


def count_chat(body: dict[str, Any], headers: Any) -> int:
    status, payload = post_json(ENGINE, "/apply-template", body, headers)
    if status != 200:
        raise CountError(f"/apply-template -> {status}")
    prompt = payload.get("prompt") if isinstance(payload, dict) else None
    if not isinstance(prompt, str):
        raise CountError("/apply-template returned no prompt")
    return tokenize_text(prompt, headers) + count_images(body.get("messages")) * IMAGE_ALLOWANCE


def count_anthropic(body: dict[str, Any], headers: Any) -> int:
    status, payload = post_json(ENGINE, "/v1/messages/count_tokens", body, headers)
    if status != 200:
        raise CountError(f"/v1/messages/count_tokens -> {status}")
    tokens = payload.get("input_tokens") if isinstance(payload, dict) else None
    if not isinstance(tokens, int):
        raise CountError("/v1/messages/count_tokens returned no input_tokens")
    return tokens + count_images(body.get("messages")) * IMAGE_ALLOWANCE


def count_completions(body: dict[str, Any], headers: Any) -> int:
    prompt = body.get("prompt")
    if isinstance(prompt, list) and prompt and all(isinstance(item, int) for item in prompt):
        return len(prompt)
    if isinstance(prompt, str):
        text = prompt
    elif isinstance(prompt, list):
        text = "\n".join(item for item in prompt if isinstance(item, str))
    else:
        raise CountError("completions prompt is not text")
    return tokenize_text(text, headers) + RAW_MARGIN


def count_responses(body: dict[str, Any], headers: Any) -> int:
    return tokenize_text(responses_text(body), headers) + RAW_MARGIN + count_images(body) * IMAGE_ALLOWANCE


def count_prompt(path: str, body: dict[str, Any], headers: Any) -> int:
    if path == "/v1/messages":
        return count_anthropic(body, headers)
    if path == "/v1/completions":
        return count_completions(body, headers)
    if path == "/v1/responses":
        return count_responses(body, headers)
    return count_chat(body, headers)


def max_tokens_field(path: str, body: dict[str, Any]) -> str:
    if path == "/v1/responses":
        return "max_output_tokens"
    if path == "/v1/chat/completions" and "max_completion_tokens" in body:
        return "max_completion_tokens"
    return "max_tokens"


def enforce(path: str, body: dict[str, Any], headers: Any) -> int:
    """Reject or clamp the request so prompt + output fits SMALL_CTX."""
    prompt_tokens = count_prompt(path, body, headers)
    remaining = SMALL_CTX - prompt_tokens
    if remaining <= 0:
        raise ValueError(
            f"model {SMALL_MODEL!r} allows {SMALL_CTX} context tokens; "
            f"the prompt alone needs {prompt_tokens}"
        )
    field = max_tokens_field(path, body)
    requested = body.get(field)
    if isinstance(requested, bool) or not isinstance(requested, int) or requested <= 0:
        body[field] = remaining
    elif requested > remaining:
        raise ValueError(
            f"model {SMALL_MODEL!r} allows {SMALL_CTX} context tokens; "
            f"this request needs {prompt_tokens} prompt + {requested} output"
        )
    return prompt_tokens


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    server_version = "q4-model-alias"

    def log_message(self, fmt: str, *args: Any) -> None:
        log.info("%s - %s", self.address_string(), fmt % args)

    def _send_json(self, status: int, payload: Any) -> None:
        body = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)
        self.close_connection = True

    def _error(self, path: str, status: int, message: str) -> None:
        if path == "/v1/messages":
            payload = {"type": "error", "error": {"type": "invalid_request_error", "message": message}}
        else:
            payload = {"error": {"type": "invalid_request_error", "message": message}}
        self._send_json(status, payload)

    def _read_body(self) -> bytes:
        length = self.headers.get("Content-Length")
        if length is not None:
            size = int(length)
            if size < 0 or size > MAX_BODY:
                raise ValueError("request body is too large")
            return self.rfile.read(size)
        if "chunked" in (self.headers.get("Transfer-Encoding") or "").lower():
            data = bytearray()
            while True:
                line = self.rfile.readline(65536).strip()
                size = int(line.split(b";", 1)[0], 16)
                if size == 0:
                    self.rfile.readline()
                    break
                data += self.rfile.read(size)
                self.rfile.read(2)
                if len(data) > MAX_BODY:
                    raise ValueError("request body is too large")
            return bytes(data)
        return b""

    def _models(self) -> None:
        created = int(time.time())
        owned_by = "basalt"
        architecture = None
        headers = {}
        auth = self.headers.get("Authorization")
        if auth:
            headers["Authorization"] = auth
        api_key = self.headers.get("x-api-key")
        if api_key:
            headers["x-api-key"] = api_key
        conn = http.client.HTTPConnection(*UPSTREAM, timeout=COUNT_TIMEOUT)
        try:
            conn.request("GET", "/v1/models", headers=headers)
            response = conn.getresponse()
            raw = response.read()
            if response.status != 200:
                self.send_response(response.status)
                self.send_header("Content-Type", response.getheader("Content-Type") or "application/json")
                self.send_header("Content-Length", str(len(raw)))
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(raw)
                self.close_connection = True
                return
            payload = json.loads(raw)
            data = payload.get("data") or payload.get("models") or []
            if data and isinstance(data[0], dict):
                created = data[0].get("created", created)
                owned_by = data[0].get("owned_by", owned_by)
                architecture = data[0].get("architecture")
        except (OSError, ValueError, http.client.HTTPException) as error:
            log.warning("model list upstream failed: %s", error)
            self._send_json(502, {"error": {"type": "server_error", "message": "engine unavailable"}})
            return
        finally:
            conn.close()

        def entry(name: str, context: int) -> dict[str, Any]:
            item: dict[str, Any] = {
                "id": name,
                "object": "model",
                "created": created,
                "owned_by": owned_by,
                "status": {"value": "loaded"},
                "asleep": False,
                "meta": {"n_ctx": context},
            }
            if architecture:
                item["architecture"] = copy.deepcopy(architecture)
            return item

        models = [entry(FULL_MODEL, FULL_CTX), entry(SMALL_MODEL, SMALL_CTX)]
        self._send_json(200, {"object": "list", "data": models, "models": models})

    def _forward(self, method: str, path: str, body: bytes | None) -> None:
        headers = upstream_headers(self.headers)
        if body is not None:
            headers["Content-Length"] = str(len(body))
        conn = http.client.HTTPConnection(*UPSTREAM, timeout=UPSTREAM_TIMEOUT)
        try:
            conn.request(method, path, body=body, headers=headers)
            response = conn.getresponse()
            chunked = "chunked" in (response.getheader("Transfer-Encoding") or "").lower()
            self.send_response(response.status)
            for name, value in response.getheaders():
                lower = name.lower()
                if lower in HOP_BY_HOP or lower == "content-length":
                    continue
                self.send_header(name, value)
            if not chunked:
                length = response.getheader("Content-Length")
                if length is not None:
                    self.send_header("Content-Length", length)
            self.send_header("Connection", "close")
            self.end_headers()
            self.close_connection = True
            while True:
                chunk = response.read(65536)
                if not chunk:
                    break
                self.wfile.write(chunk)
                self.wfile.flush()
        except (BrokenPipeError, ConnectionResetError):
            self.close_connection = True
        except (OSError, http.client.HTTPException) as error:
            log.warning("upstream failed for %s %s: %s", method, path, error)
            if not self.wfile.closed:
                try:
                    self._send_json(502, {"error": {"type": "server_error", "message": "upstream unavailable"}})
                except (BrokenPipeError, ConnectionResetError):
                    pass
            self.close_connection = True
        finally:
            conn.close()

    def do_GET(self) -> None:
        path = self.path.split("?", 1)[0]
        if path in ("/v1/models", "/models"):
            self._models()
            return
        if path not in ROUTES:
            self._send_json(404, {"error": {"message": "not found"}})
            return
        self._forward("GET", self.path, None)

    def do_POST(self) -> None:
        path = self.path.split("?", 1)[0]
        if path not in ROUTES:
            self._send_json(404, {"error": {"message": "not found"}})
            return
        try:
            raw = self._read_body()
        except (ValueError, OSError) as error:
            self._error(path, 400, str(error))
            return
        body = raw
        rewritten = raw
        tokens = None
        try:
            payload = json.loads(raw) if raw else None
        except ValueError:
            payload = None
        if isinstance(payload, dict):
            model = payload.get("model")
            if isinstance(model, str) and model.strip() == SMALL_MODEL:
                try:
                    tokens = enforce(path, payload, self.headers)
                except CountError as error:
                    log.warning("cannot count %s for %s: %s", model, path, error)
                    auth = self.headers.get("Authorization") or self.headers.get("x-api-key")
                    if not auth:
                        # Let the upstream answer the missing key; rewriting still applies.
                        pass
                    else:
                        self._error(path, 503, "cannot verify the 96K context for this request")
                        return
                except ValueError as error:
                    self._error(path, 400, str(error))
                    return
                payload["model"] = FULL_MODEL
                rewritten = json.dumps(payload, ensure_ascii=False, separators=(",", ":")).encode("utf-8")
        if tokens is not None:
            log.info("%s %s model=%s prompt_tokens=%d", self.command, path, SMALL_MODEL, tokens)
        self._forward("POST", self.path, rewritten)


def main() -> int:
    logging.basicConfig(
        level=logging.INFO,
        format="%(asctime)s %(levelname)s %(message)s",
        stream=sys.stderr,
    )
    server = ThreadingHTTPServer(LISTEN, Handler)
    server.daemon_threads = True
    log.info(
        "listening on %s:%d; %s=%d, %s=%d",
        LISTEN[0],
        LISTEN[1],
        FULL_MODEL,
        FULL_CTX,
        SMALL_MODEL,
        SMALL_CTX,
    )
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
