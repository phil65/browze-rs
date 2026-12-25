"""Smoke tests of the Python bindings against a mocked Steel API and a local Chromium."""

from __future__ import annotations

import asyncio
import gc
import importlib.metadata
import json
import os
import shutil
import signal
import socket
import subprocess
import sys
import threading
import time
import warnings
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

import browze_rs as bz
import pytest

TOKEN = "SECRET-TOKEN-123"
SID = "5f1c3a6e-0d3e-4b7a-9a43-6a0d3c1e2b11"


def steel_session(
    status: str = "live", metadata: dict[str, str] | None = None
) -> dict[str, Any]:
    return {
        "id": SID,
        "createdAt": "2026-12-12T10:00:00Z",
        "status": status,
        "timeout": 300000,
        "websocketUrl": f"wss://connect.steel.dev?sessionId={SID}&token={TOKEN}",
        "debugUrl": f"https://api.steel.dev/v1/sessions/{SID}/player?token={TOKEN}",
        "metadata": metadata if metadata is not None else {"browze": "default"},
    }


class MockSteel:
    """A tiny threaded HTTP server speaking the Steel session endpoints."""

    def __init__(self) -> None:
        self.requests: list[tuple[str, str, Any]] = []
        mock = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *args: object) -> None:
                pass

            def _body(self) -> Any:
                length = int(self.headers.get("Content-Length") or 0)
                raw = self.rfile.read(length) if length else b""
                return json.loads(raw) if raw else None

            def _send(self, code: int, payload: Any) -> None:
                body = json.dumps(payload).encode()
                self.send_response(code)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

            def do_POST(self) -> None:
                body = self._body()
                mock.requests.append(("POST", self.path, body))
                if self.path == "/v1/sessions":
                    self._send(201, steel_session(metadata=body.get("metadata")))
                elif self.path.endswith("/release"):
                    self._send(200, {"success": True, "message": "ok"})
                else:
                    self._send(404, {"message": "nope"})

            def do_GET(self) -> None:
                mock.requests.append(("GET", self.path, None))
                if self.path.startswith("/v1/sessions?") or self.path == "/v1/sessions":
                    self._send(200, {"sessions": [steel_session()], "nextCursor": None})
                elif self.path == f"/v1/sessions/{SID}":
                    self._send(200, steel_session())
                else:
                    self._send(404, {"message": "not found"})

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}"
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()

    def count(self, verb: str, suffix: str) -> int:
        return sum(1 for v, p, _ in self.requests if v == verb and p.endswith(suffix))

    def close(self) -> None:
        self.server.shutdown()


@pytest.fixture
def steel():
    mock = MockSteel()
    yield mock
    mock.close()


def browsers_for(mock: MockSteel) -> bz.Browsers:
    return bz.open("steel", base_url=mock.url, api_key="k")


async def wait_for(cond, timeout: float = 3.0) -> bool:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if cond():
            return True
        await asyncio.sleep(0.02)
    return cond()


def test_import_is_fast() -> None:
    code = "import time; t=time.perf_counter(); import browze_rs; print(time.perf_counter()-t)"
    out = subprocess.run(
        [sys.executable, "-c", code], capture_output=True, text=True, check=True
    )
    assert float(out.stdout) < 0.5


async def test_async_with_launch_closes(steel: MockSteel) -> None:
    browsers = browsers_for(steel)
    assert browsers.provider == "steel"
    assert browsers.capabilities["idle_timeout"] is True
    async with browsers.launch(
        max_duration=120, viewport=(800, 600), labels={"team": "a"}
    ) as session:
        assert session.cdp_url and TOKEN in session.cdp_url
        assert session.status == "running"
        assert session.owned
        assert TOKEN not in repr(session)
        assert TOKEN not in json.dumps(session.to_dict(), default=str)
        assert TOKEN in json.dumps(session.to_dict(reveal=True), default=str)
    assert session.closed
    assert steel.count("POST", "/release") == 1
    _, _, body = next(r for r in steel.requests if r[1] == "/v1/sessions")
    assert body["timeout"] == 120000
    assert body["dimensions"] == {"width": 800, "height": 600}
    assert body["metadata"] == {"browze": "default", "team": "a"}


async def test_await_launch_and_session_context(steel: MockSteel) -> None:
    browsers = browsers_for(steel)
    session = await browsers.launch()
    async with session:
        assert session.id == SID
    assert steel.count("POST", "/release") == 1
    await session.close()  # idempotent
    assert steel.count("POST", "/release") == 1


async def test_unclosed_session_warns_and_is_closed(steel: MockSteel) -> None:
    browsers = browsers_for(steel)
    session = await browsers.launch()
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        del session
        gc.collect()
    assert any(issubclass(w.category, ResourceWarning) for w in caught), caught
    assert await wait_for(lambda: steel.count("POST", "/release") == 1)


async def test_detached_session_is_left_running(steel: MockSteel) -> None:
    browsers = browsers_for(steel)
    session = await browsers.launch()
    session.detach()
    with warnings.catch_warnings(record=True) as caught:
        warnings.simplefilter("always")
        del session
        gc.collect()
    assert not [w for w in caught if "was not closed" in str(w.message)]
    await asyncio.sleep(0.1)
    assert steel.count("POST", "/release") == 0


async def test_unsupported_options_raise_before_any_request(steel: MockSteel) -> None:
    browsers = browsers_for(steel)
    with pytest.raises(bz.UnsupportedError):
        await browsers.launch(start_url="https://example.com")
    with pytest.raises(bz.UnsupportedError):
        browsers.validate(keep_alive=False)
    with pytest.raises(bz.InvalidOptionError):
        await browsers.launch(region="mars-1")
    with pytest.raises(TypeError):
        browsers.launch(timeout=5)
    assert steel.count("POST", "/v1/sessions") == 0


async def test_proxy_and_extra_dicts(steel: MockSteel) -> None:
    browsers = browsers_for(steel)
    async with browsers.launch(
        proxy={"type": "managed", "country": "de"},
        extra={"blockAds": True},
    ):
        pass
    _, _, body = next(r for r in steel.requests if r[1] == "/v1/sessions")
    assert body["useProxy"] == {"geolocation": {"country": "DE"}}
    assert body["blockAds"] is True
    with pytest.raises(ValueError):
        browsers.launch(proxy={"type": "teleport"})
    before = steel.count("POST", "/v1/sessions")
    for proxy in [
        {"type": "managed", "countryCode": "DE"},
        {"type": "custom", "server": "http://p:1", "user": "u"},
    ]:
        with pytest.raises(ValueError, match="unknown field"):
            browsers.launch(proxy=proxy)
    assert steel.count("POST", "/v1/sessions") == before


async def test_list_and_reap(steel: MockSteel) -> None:
    browsers = browsers_for(steel)
    sessions = await browsers.list_sessions(labels={"browze": "default"})
    assert [s.id for s in sessions] == [SID]
    assert not sessions[0].owned
    assert await browsers.reap() == [SID]
    assert steel.count("POST", "/release") == 1


async def test_errors_map_to_exceptions(steel: MockSteel) -> None:
    browsers = browsers_for(steel)
    with pytest.raises(bz.NotFoundError):
        await browsers.get_session("missing")
    with pytest.raises(bz.UnsupportedError):
        await browsers.create_profile("x")
    with pytest.raises(bz.ConfigError):
        bz.open("browserbase", base_url="http://127.0.0.1:9")


def _local_or_skip() -> None:
    names = [
        "google-chrome-stable",
        "google-chrome",
        "chromium",
        "chromium-browser",
        "chrome",
    ]
    if not (os.environ.get("CHROME_PATH") or any(shutil.which(n) for n in names)):
        pytest.skip("no Chrome/Chromium installed")


def _alive(pid: int) -> bool:
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    stat = f"/proc/{pid}/stat"
    return not (
        os.path.exists(stat) and open(stat).read().rsplit(")", 1)[1].split()[0] == "Z"
    )


@pytest.mark.skipif(sys.platform == "win32", reason="process checks use POSIX signals")
async def test_local_browser_lives_with_its_session() -> None:
    _local_or_skip()
    browsers = bz.open("local", no_sandbox=True)
    async with browsers.launch(viewport=(800, 600)) as session:
        assert session.cdp_url.startswith("ws://127.0.0.1:")
        pid = session.raw["pid"]
        assert _alive(pid)
        listed = await browsers.list_sessions()
        assert [s.id for s in listed] == [session.id]
    assert await wait_for(lambda: not _alive(pid), 5)


def test_cli_entry_point_and_command_name() -> None:
    out = subprocess.run(
        [sys.executable, "-m", "browze_rs", "providers", "--json"],
        capture_output=True,
        text=True,
        check=True,
    )
    assert [row["provider"] for row in json.loads(out.stdout)] == [
        "local",
        "steel",
        "browserbase",
        "kernel",
    ]
    scripts = [
        ep.name
        for ep in importlib.metadata.distribution("browze-rs").entry_points
        if ep.group == "console_scripts"
    ]
    assert scripts == ["browze"]


@pytest.mark.skipif(sys.platform == "win32", reason="sends a POSIX signal")
def test_ctrl_c_ends_the_command_during_a_request() -> None:
    with socket.create_server(("127.0.0.1", 0)) as server:  # accepts, never answers
        url = f"http://127.0.0.1:{server.getsockname()[1]}"
        args = ["-p", "steel", "--base-url", url, "session", "list"]
        process = subprocess.Popen([sys.executable, "-m", "browze_rs", *args])
        try:
            server.settimeout(20)
            connection, _ = server.accept()
            with connection:
                process.send_signal(signal.SIGINT)
                assert process.wait(5) == -signal.SIGINT
        finally:
            process.kill()
            process.wait()


@pytest.mark.skipif(sys.platform == "win32", reason="the exit watchdog is Unix-only")
@pytest.mark.parametrize("exit_call", ["pass", "os._exit(0)"])
def test_local_browser_dies_with_the_interpreter(exit_call: str) -> None:
    _local_or_skip()
    script = f"""
import asyncio, os, browze_rs as bz
async def main():
    global session
    session = await bz.open("local", no_sandbox=True).launch()
    print(session.raw["pid"], flush=True)
asyncio.run(main())
{exit_call}
"""
    out = subprocess.run(
        [sys.executable, "-c", script],
        check=False,
        capture_output=True,
        text=True,
        timeout=60,
    )
    pid = int(out.stdout.strip().splitlines()[0])
    deadline = time.monotonic() + 5
    while _alive(pid) and time.monotonic() < deadline:
        time.sleep(0.05)
    assert not _alive(pid), f"browser {pid} outlived the interpreter ({exit_call})"
