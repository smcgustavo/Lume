#!/usr/bin/env python3
"""
Benchmark comparativo: Lume vs Google Chrome vs Microsoft Edge
Mede:
  1. Tempo de carregamento de páginas (Cold Start + Load, DOMContentLoaded, Load, TTFB)
     via Chrome DevTools Protocol (CDP) em todos os 3 navegadores.
  2. Uso de memória RAM (Private Working Set em MB, mesma métrica do Gerenciador de
     Tarefas do Windows e do medidor interno do Lume) somando toda a árvore de processos.
  3. Cenário de múltiplas abas abertas simultaneamente.

Zero dependências externas (usa apenas a biblioteca padrão do Python 3 no Windows).
"""

from __future__ import annotations

import argparse
import base64
import ctypes
import ctypes.wintypes as wt
import datetime
import json
import os
import platform
import shutil
import socket
import statistics
import struct
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import asdict, dataclass
from pathlib import Path
from typing import Any


# ---------------------------------------------------------------------------
# Configurações padrão
# ---------------------------------------------------------------------------

DEFAULT_URLS = [
    "https://example.com",
    "https://en.wikipedia.org/wiki/Rust_(programming_language)",
    "https://github.com/smcgustavo/Lume",
    "https://news.ycombinator.com",
    "https://www.youtube.com",
]

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_LUME_PATHS = [
    REPO_ROOT / "target" / "release" / "browser-ui.exe",
    REPO_ROOT / "target" / "debug" / "browser-ui.exe",
]
DEFAULT_CHROME_PATHS = [
    Path(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
    Path(r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe"),
    Path(os.environ.get("LOCALAPPDATA", "")) / r"Google\Chrome\Application\chrome.exe",
]
DEFAULT_EDGE_PATHS = [
    Path(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
    Path(r"C:\Program Files\Microsoft\Edge\Application\msedge.exe"),
]
DEFAULT_FIREFOX_PATHS = [
    Path(r"C:\Program Files\Mozilla Firefox\firefox.exe"),
    Path(r"C:\Program Files (x86)\Mozilla Firefox\firefox.exe"),
    Path(os.environ.get("LOCALAPPDATA", "")) / r"Mozilla Firefox\firefox.exe",
]


# ---------------------------------------------------------------------------
# Win32: Private Working Set de toda a árvore de processos (igual ao memory.rs)
# ---------------------------------------------------------------------------

TH32CS_SNAPPROCESS = 0x00000002
PROCESS_QUERY_LIMITED_INFORMATION = 0x1000
INVALID_HANDLE_VALUE = ctypes.c_void_p(-1).value


class PROCESSENTRY32W(ctypes.Structure):
    _fields_ = [
        ("dwSize", wt.DWORD),
        ("cntUsage", wt.DWORD),
        ("th32ProcessID", wt.DWORD),
        ("th32DefaultHeapID", ctypes.c_size_t),
        ("th32ModuleID", wt.DWORD),
        ("cntThreads", wt.DWORD),
        ("th32ParentProcessID", wt.DWORD),
        ("pcPriClassBase", wt.LONG),
        ("dwFlags", wt.DWORD),
        ("szExeFile", wt.WCHAR * 260),
    ]


class PROCESS_MEMORY_COUNTERS_EX(ctypes.Structure):
    _fields_ = [
        ("cb", wt.DWORD),
        ("PageFaultCount", wt.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
        ("PrivateUsage", ctypes.c_size_t),
    ]


class PROCESS_MEMORY_COUNTERS_EX2(ctypes.Structure):
    _fields_ = [
        ("cb", wt.DWORD),
        ("PageFaultCount", wt.DWORD),
        ("PeakWorkingSetSize", ctypes.c_size_t),
        ("WorkingSetSize", ctypes.c_size_t),
        ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPagedPoolUsage", ctypes.c_size_t),
        ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
        ("QuotaNonPagedPoolUsage", ctypes.c_size_t),
        ("PagefileUsage", ctypes.c_size_t),
        ("PeakPagefileUsage", ctypes.c_size_t),
        ("PrivateUsage", ctypes.c_size_t),
        ("PrivateWorkingSetSize", ctypes.c_size_t),
        ("SharedCommitUsage", ctypes.c_uint64),
    ]


if sys.platform == "win32":
    _kernel32 = ctypes.WinDLL("kernel32", use_last_error=True)

    _kernel32.CreateToolhelp32Snapshot.argtypes = [wt.DWORD, wt.DWORD]
    _kernel32.CreateToolhelp32Snapshot.restype = wt.HANDLE

    _kernel32.Process32FirstW.argtypes = [wt.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
    _kernel32.Process32FirstW.restype = wt.BOOL

    _kernel32.Process32NextW.argtypes = [wt.HANDLE, ctypes.POINTER(PROCESSENTRY32W)]
    _kernel32.Process32NextW.restype = wt.BOOL

    _kernel32.OpenProcess.argtypes = [wt.DWORD, wt.BOOL, wt.DWORD]
    _kernel32.OpenProcess.restype = wt.HANDLE

    _kernel32.CloseHandle.argtypes = [wt.HANDLE]
    _kernel32.CloseHandle.restype = wt.BOOL

    _kernel32.K32GetProcessMemoryInfo.argtypes = [wt.HANDLE, ctypes.c_void_p, wt.DWORD]
    _kernel32.K32GetProcessMemoryInfo.restype = wt.BOOL


def _process_private_working_set_bytes(pid: int) -> int | None:
    handle = _kernel32.OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, False, pid)
    if not handle:
        return None
    try:
        c2 = PROCESS_MEMORY_COUNTERS_EX2()
        c2.cb = ctypes.sizeof(PROCESS_MEMORY_COUNTERS_EX2)
        if _kernel32.K32GetProcessMemoryInfo(handle, ctypes.byref(c2), c2.cb):
            if c2.PrivateWorkingSetSize > 0:
                return int(c2.PrivateWorkingSetSize)
        c1 = PROCESS_MEMORY_COUNTERS_EX()
        c1.cb = ctypes.sizeof(PROCESS_MEMORY_COUNTERS_EX)
        if _kernel32.K32GetProcessMemoryInfo(handle, ctypes.byref(c1), c1.cb):
            return int(c1.WorkingSetSize)
        return None
    finally:
        _kernel32.CloseHandle(handle)


def measure_process_tree_ram_mb(root_pid: int) -> tuple[float, int]:
    """Retorna (ram_mb, num_processos) usando Private Working Set de toda a árvore."""
    snap = _kernel32.CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)
    if not snap or snap == INVALID_HANDLE_VALUE:
        b = _process_private_working_set_bytes(root_pid) or 0
        return b / (1024.0 * 1024.0), (1 if b > 0 else 0)

    pairs: list[tuple[int, int]] = []
    try:
        entry = PROCESSENTRY32W()
        entry.dwSize = ctypes.sizeof(PROCESSENTRY32W)
        if _kernel32.Process32FirstW(snap, ctypes.byref(entry)):
            while True:
                pairs.append((int(entry.th32ProcessID), int(entry.th32ParentProcessID)))
                if not _kernel32.Process32NextW(snap, ctypes.byref(entry)):
                    break
    finally:
        _kernel32.CloseHandle(snap)

    tree: set[int] = {root_pid}
    while True:
        added = False
        for pid, ppid in pairs:
            if pid != 0 and ppid in tree and pid not in tree:
                tree.add(pid)
                added = True
        if not added:
            break

    total_bytes = 0
    alive_count = 0
    for pid in tree:
        b = _process_private_working_set_bytes(pid)
        if b is not None:
            total_bytes += b
            alive_count += 1

    return total_bytes / (1024.0 * 1024.0), alive_count


def kill_process_tree(pid: int) -> None:
    try:
        subprocess.run(
            ["taskkill", "/F", "/T", "/PID", str(pid)],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=10,
        )
    except Exception:
        pass


# ---------------------------------------------------------------------------
# Cliente WebSocket minimalista (RFC 6455) para falar CDP em localhost
# ---------------------------------------------------------------------------


class SimpleCDPClient:
    def __init__(self, ws_url: str, timeout: float = 10.0) -> None:
        parsed = urllib.parse.urlparse(ws_url)
        host = parsed.hostname or "127.0.0.1"
        port = parsed.port or 80
        path = parsed.path or "/"
        if parsed.query:
            path += "?" + parsed.query

        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        self._msg_id = 0

        key = base64.b64encode(os.urandom(16)).decode("ascii")
        req = (
            f"GET {path} HTTP/1.1\r\n"
            f"Host: {host}:{port}\r\n"
            f"Upgrade: websocket\r\n"
            f"Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            f"Sec-WebSocket-Version: 13\r\n\r\n"
        )
        self.sock.sendall(req.encode("ascii"))

        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = self.sock.recv(4096)
            if not chunk:
                raise ConnectionError("Handshake WebSocket encerrado inesperadamente")
            buf += chunk
        header_end = buf.index(b"\r\n\r\n") + 4
        header = buf[:header_end].decode("latin1", errors="replace")
        if "101" not in header.splitlines()[0]:
            raise ConnectionError(f"Handshake WebSocket falhou: {header.splitlines()[0]}")
        self._leftover = buf[header_end:]

    def close(self) -> None:
        try:
            self.sock.close()
        except Exception:
            pass

    def _recv_exact(self, n: int) -> bytes:
        data = bytearray()
        if self._leftover:
            take = min(n, len(self._leftover))
            data.extend(self._leftover[:take])
            self._leftover = self._leftover[take:]
        while len(data) < n:
            chunk = self.sock.recv(n - len(data))
            if not chunk:
                raise ConnectionError("Conexão WebSocket fechada")
            data.extend(chunk)
        return bytes(data)

    def _send_text(self, text: str) -> None:
        payload = text.encode("utf-8")
        mask = os.urandom(4)
        header = bytearray([0x81])  # FIN + text frame
        length = len(payload)
        if length < 126:
            header.append(0x80 | length)
        elif length < 65536:
            header.append(0x80 | 126)
            header.extend(struct.pack("!H", length))
        else:
            header.append(0x80 | 127)
            header.extend(struct.pack("!Q", length))
        header.extend(mask)
        masked = bytes(b ^ mask[i % 4] for i, b in enumerate(payload))
        self.sock.sendall(bytes(header) + masked)

    def _recv_frame(self) -> tuple[int, bytes]:
        b1, b2 = self._recv_exact(2)
        opcode = b1 & 0x0F
        masked = (b2 & 0x80) != 0
        length = b2 & 0x7F
        if length == 126:
            length = struct.unpack("!H", self._recv_exact(2))[0]
        elif length == 127:
            length = struct.unpack("!Q", self._recv_exact(8))[0]
        mask_key = self._recv_exact(4) if masked else b""
        payload = self._recv_exact(length)
        if masked:
            payload = bytes(b ^ mask_key[i % 4] for i, b in enumerate(payload))
        return opcode, payload

    def send_command(self, method: str, params: dict[str, Any] | None = None) -> dict[str, Any]:
        self._msg_id += 1
        cid = self._msg_id
        msg = {"id": cid, "method": method, "params": params or {}}
        self._send_text(json.dumps(msg))

        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline:
            opcode, payload = self._recv_frame()
            if opcode == 0x8:  # close
                raise ConnectionError("CDP fechou a conexão")
            if opcode == 0x9:  # ping -> pong
                continue
            if opcode in (0x1, 0x0):
                parsed = json.loads(payload.decode("utf-8", errors="replace"))
                if parsed.get("id") == cid:
                    return parsed
        raise TimeoutError(f"Timeout aguardando resposta CDP para {method}")

    def evaluate_json(self, expression: str) -> Any:
        res = self.send_command(
            "Runtime.evaluate",
            {
                "expression": f"JSON.stringify((() => {{ {expression} }})())",
                "returnByValue": True,
            },
        )
        val = res.get("result", {}).get("result", {}).get("value")
        if val is None:
            return None
        return json.loads(val)


class SimpleBiDiClient(SimpleCDPClient):
    """Cliente WebDriver BiDi (Firefox --remote-debugging-port) reutilizando o WebSocket."""

    def __init__(self, port: int, timeout: float = 10.0) -> None:
        super().__init__(f"ws://127.0.0.1:{port}/session", timeout=timeout)
        self.send_command("session.new", {"capabilities": {}})

    def get_contexts(self) -> list[dict[str, Any]]:
        res = self.send_command("browsingContext.getTree", {})
        return res.get("result", {}).get("contexts", []) or []

    def pick_context(self, expected_url: str) -> str | None:
        contexts = self.get_contexts()
        if not contexts:
            return None
        expected_host = urllib.parse.urlparse(expected_url).netloc.lower()
        for ctx in contexts:
            u = (ctx.get("url") or "").lower()
            if expected_host and expected_host in u:
                return ctx.get("context")
        for ctx in contexts:
            u = (ctx.get("url") or "").lower()
            if u and not u.startswith(("about:", "chrome:", "moz-extension:")):
                return ctx.get("context")
        return contexts[0].get("context")

    def evaluate_json_in_context(self, context_id: str, expression: str) -> Any:
        res = self.send_command(
            "script.evaluate",
            {
                "expression": f"JSON.stringify((() => {{ {expression} }})())",
                "target": {"context": context_id},
                "awaitPromise": False,
            },
        )
        val = res.get("result", {}).get("result", {}).get("value")
        if val is None:
            return None
        return json.loads(val)


# ---------------------------------------------------------------------------
# Utilitários de detecção e execução dos navegadores
# ---------------------------------------------------------------------------


def find_free_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def first_existing(paths: list[Path]) -> Path | None:
    for p in paths:
        if p.is_file():
            return p
    return None


def get_file_version_win(path: Path, browser_key: str = "") -> str:
    try:
        out = subprocess.check_output(
            [
                "powershell",
                "-NoProfile",
                "-Command",
                f"(Get-Item '{path}').VersionInfo.ProductVersion",
            ],
            text=True,
            timeout=5,
        ).strip()
        if out:
            return out
    except Exception:
        pass
    if browser_key == "lume":
        cargo_toml = REPO_ROOT / "Cargo.toml"
        if cargo_toml.is_file():
            for line in cargo_toml.read_text(encoding="utf-8", errors="ignore").splitlines():
                line = line.strip()
                if line.startswith("version") and "=" in line:
                    return line.split("=", 1)[1].strip().strip('"').strip("'")
    return "desconhecida"


def fetch_cdp_pages(port: int) -> list[dict[str, Any]]:
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{port}/json", timeout=1.0) as resp:
            data = json.loads(resp.read().decode("utf-8", errors="replace"))
            return [t for t in data if t.get("type") == "page" and t.get("webSocketDebuggerUrl")]
    except Exception:
        return []


def pick_target_page(pages: list[dict[str, Any]], expected_url: str) -> dict[str, Any] | None:
    if not pages:
        return None
    expected_host = urllib.parse.urlparse(expected_url).netloc.lower()
    # Prioriza a aba cuja URL corresponde ao host esperado
    for p in pages:
        u = (p.get("url") or "").lower()
        if expected_host and expected_host in u:
            return p
    # Caso contrário, qualquer página que não seja interna/vazia
    for p in pages:
        u = (p.get("url") or "").lower()
        if u and not u.startswith(("about:", "chrome:", "edge:", "devtools:")):
            return p
    return pages[0]


def launch_browser(
    browser_key: str,
    exe_path: Path,
    urls: list[str],
    profile_dir: Path,
    cdp_port: int,
) -> subprocess.Popen[bytes]:
    env = os.environ.copy()

    if browser_key == "lume":
        env["LOCALAPPDATA"] = str(profile_dir)
        env["WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"] = f"--remote-debugging-port={cdp_port}"
        cmd = [str(exe_path)]
        for u in urls:
            cmd.extend(["--url", u])
        return subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    if browser_key == "firefox":
        env["MOZ_NO_REMOTE"] = "1"
        # Suprime telas de boas-vindas e verificação de navegador padrão no perfil limpo
        user_js = (
            'user_pref("browser.shell.checkDefaultBrowser", false);\n'
            'user_pref("browser.aboutwelcome.enabled", false);\n'
            'user_pref("trailhead.firstrun.didSeeAboutWelcome", true);\n'
            'user_pref("startup.homepage_welcome_url", "");\n'
            'user_pref("startup.homepage_welcome_url.additional", "");\n'
            'user_pref("startup.homepage_override_url", "");\n'
            'user_pref("datareporting.policy.dataSubmissionPolicyBypassNotification", true);\n'
        )
        (profile_dir / "user.js").write_text(user_js, encoding="utf-8")
        cmd = [
            str(exe_path),
            "-profile",
            str(profile_dir),
            "--new-instance",
            "-wait-for-browser",
            f"--remote-debugging-port={cdp_port}",
            "-width",
            "1280",
            "-height",
            "800",
        ]
        if len(urls) == 1:
            cmd.append(urls[0])
        else:
            for u in urls:
                cmd.extend(["-new-tab", u])
        return subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    common_flags = [
        f"--user-data-dir={profile_dir}",
        f"--remote-debugging-port={cdp_port}",
        "--remote-allow-origins=*",
        "--no-first-run",
        "--no-default-browser-check",
        "--disable-fre",
        "--no-service-autorun",
        "--window-size=1280,800",
    ]
    cmd = [str(exe_path), *common_flags, *urls]
    return subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


# ---------------------------------------------------------------------------
# Estruturas de resultado
# ---------------------------------------------------------------------------


@dataclass
class PageRunResult:
    browser: str
    url: str
    run_index: int
    ok: bool
    error: str | None = None
    final_url: str | None = None
    wall_load_ms: float | None = None
    dom_content_loaded_ms: float | None = None
    page_load_ms: float | None = None
    ttfb_ms: float | None = None
    ram_settled_mb: float | None = None
    ram_peak_mb: float | None = None
    process_count: int | None = None


@dataclass
class MultiTabResult:
    browser: str
    run_index: int
    tab_count: int
    ok: bool
    error: str | None = None
    ram_settled_mb: float | None = None
    ram_peak_mb: float | None = None
    process_count: int | None = None


# ---------------------------------------------------------------------------
# Execução de um teste de página única
# ---------------------------------------------------------------------------

PERF_JS = """
const nav = performance.getEntriesByType('navigation')[0];
return {
  readyState: document.readyState,
  href: location.href,
  title: document.title,
  domContentLoaded: nav ? (nav.domContentLoadedEventEnd - nav.startTime) : null,
  loadEventEnd: nav ? (nav.loadEventEnd - nav.startTime) : null,
  ttfb: nav ? (nav.responseStart - nav.requestStart) : null
};
"""


def run_single_page_test(
    browser_key: str,
    exe_path: Path,
    url: str,
    run_index: int,
    timeout_s: float,
    settle_s: float,
) -> PageRunResult:
    profile_dir = Path(tempfile.mkdtemp(prefix=f"bench_{browser_key}_"))
    cdp_port = find_free_port()
    proc: subprocess.Popen[bytes] | None = None
    cdp: SimpleCDPClient | None = None
    ram_peak = 0.0

    try:
        t0 = time.perf_counter()
        proc = launch_browser(browser_key, exe_path, [url], profile_dir, cdp_port)

        deadline = t0 + timeout_s
        ws_url: str | None = None
        perf_data: dict[str, Any] | None = None
        wall_load_ms: float | None = None

        # 1. Aguarda CDP/BiDi subir e a página alvo concluir o carregamento
        bidi: SimpleBiDiClient | None = None
        while time.perf_counter() < deadline:
            if proc.poll() is not None:
                return PageRunResult(
                    browser=browser_key,
                    url=url,
                    run_index=run_index,
                    ok=False,
                    error=f"Processo encerrou prematuramente (code={proc.returncode})",
                )

            ram_now, _ = measure_process_tree_ram_mb(proc.pid)
            if ram_now > ram_peak:
                ram_peak = ram_now

            if browser_key == "firefox":
                if bidi is None:
                    try:
                        bidi = SimpleBiDiClient(cdp_port, timeout=4.0)
                    except Exception:
                        bidi = None
                if bidi is not None:
                    try:
                        ctx_id = bidi.pick_context(url)
                        if ctx_id:
                            info = bidi.evaluate_json_in_context(ctx_id, PERF_JS)
                            if info:
                                href = (info.get("href") or "").lower()
                                ready = info.get("readyState")
                                load_end = info.get("loadEventEnd") or 0
                                is_real_page = href and not href.startswith(("about:", "chrome:", "moz-extension:"))
                                if is_real_page and ready == "complete" and load_end > 0:
                                    wall_load_ms = (time.perf_counter() - t0) * 1000.0
                                    perf_data = info
                                    break
                    except Exception:
                        bidi.close()
                        bidi = None
            else:
                if cdp is None:
                    pages = fetch_cdp_pages(cdp_port)
                    target = pick_target_page(pages, url)
                    if target:
                        ws_url = target["webSocketDebuggerUrl"]
                        try:
                            cdp = SimpleCDPClient(ws_url, timeout=4.0)
                        except Exception:
                            cdp = None

                if cdp is not None:
                    try:
                        info = cdp.evaluate_json(PERF_JS)
                        if info:
                            href = (info.get("href") or "").lower()
                            ready = info.get("readyState")
                            load_end = info.get("loadEventEnd") or 0
                            is_real_page = href and not href.startswith(("about:", "chrome:", "edge:"))
                            if is_real_page and ready == "complete" and load_end > 0:
                                wall_load_ms = (time.perf_counter() - t0) * 1000.0
                                perf_data = info
                                break
                    except Exception:
                        # Navegação em andamento pode reiniciar contexto JS; reconecta
                        cdp.close()
                        cdp = None

            time.sleep(0.15)

        if bidi is not None:
            bidi.close()
            bidi = None

        if perf_data is None:
            return PageRunResult(
                browser=browser_key,
                url=url,
                run_index=run_index,
                ok=False,
                error=f"Timeout ({timeout_s:.0f}s) aguardando carregamento da página",
            )

        # 2. Aguarda estabilização da memória (amostrando a cada 0.5s)
        settle_end = time.perf_counter() + settle_s
        ram_samples: list[float] = []
        last_proc_count = 0
        while time.perf_counter() < settle_end:
            ram_now, pcount = measure_process_tree_ram_mb(proc.pid)
            if ram_now > ram_peak:
                ram_peak = ram_now
            ram_samples.append(ram_now)
            last_proc_count = pcount
            time.sleep(0.5)

        ram_settled = statistics.median(ram_samples[-3:]) if ram_samples else ram_peak

        return PageRunResult(
            browser=browser_key,
            url=url,
            run_index=run_index,
            ok=True,
            final_url=perf_data.get("href"),
            wall_load_ms=round(wall_load_ms or 0.0, 1),
            dom_content_loaded_ms=round(float(perf_data["domContentLoaded"]), 1)
            if perf_data.get("domContentLoaded") is not None
            else None,
            page_load_ms=round(float(perf_data["loadEventEnd"]), 1)
            if perf_data.get("loadEventEnd") is not None
            else None,
            ttfb_ms=round(float(perf_data["ttfb"]), 1)
            if perf_data.get("ttfb") is not None
            else None,
            ram_settled_mb=round(ram_settled, 1),
            ram_peak_mb=round(ram_peak, 1),
            process_count=last_proc_count,
        )
    except Exception as exc:
        return PageRunResult(
            browser=browser_key,
            url=url,
            run_index=run_index,
            ok=False,
            error=str(exc),
        )
    finally:
        if cdp is not None:
            cdp.close()
        if proc is not None:
            kill_process_tree(proc.pid)
            try:
                proc.wait(timeout=5)
            except Exception:
                pass
        time.sleep(0.5)
        shutil.rmtree(profile_dir, ignore_errors=True)


# ---------------------------------------------------------------------------
# Execução de cenário Multi-Abas (RAM total com todas as URLs abertas)
# ---------------------------------------------------------------------------


def run_multitab_test(
    browser_key: str,
    exe_path: Path,
    urls: list[str],
    run_index: int,
    wait_s: float,
) -> MultiTabResult:
    profile_dir = Path(tempfile.mkdtemp(prefix=f"bench_multi_{browser_key}_"))
    cdp_port = find_free_port()
    proc: subprocess.Popen[bytes] | None = None
    ram_peak = 0.0

    try:
        proc = launch_browser(browser_key, exe_path, urls, profile_dir, cdp_port)
        end_t = time.perf_counter() + wait_s
        samples: list[float] = []
        last_pcount = 0

        while time.perf_counter() < end_t:
            if proc.poll() is not None:
                return MultiTabResult(
                    browser=browser_key,
                    run_index=run_index,
                    tab_count=len(urls),
                    ok=False,
                    error=f"Processo encerrou prematuramente (code={proc.returncode})",
                )
            ram_now, pcount = measure_process_tree_ram_mb(proc.pid)
            if ram_now > ram_peak:
                ram_peak = ram_now
            samples.append(ram_now)
            last_pcount = pcount
            time.sleep(0.5)

        ram_settled = statistics.median(samples[-5:]) if samples else ram_peak
        return MultiTabResult(
            browser=browser_key,
            run_index=run_index,
            tab_count=len(urls),
            ok=True,
            ram_settled_mb=round(ram_settled, 1),
            ram_peak_mb=round(ram_peak, 1),
            process_count=last_pcount,
        )
    except Exception as exc:
        return MultiTabResult(
            browser=browser_key,
            run_index=run_index,
            tab_count=len(urls),
            ok=False,
            error=str(exc),
        )
    finally:
        if proc is not None:
            kill_process_tree(proc.pid)
            try:
                proc.wait(timeout=5)
            except Exception:
                pass
        time.sleep(0.5)
        shutil.rmtree(profile_dir, ignore_errors=True)


# ---------------------------------------------------------------------------
# Agregação e formatação de relatório (Terminal + Markdown)
# ---------------------------------------------------------------------------


def median_or_none(values: list[float | None]) -> float | None:
    clean = [v for v in values if v is not None]
    return round(statistics.median(clean), 1) if clean else None


def fmt_num(val: float | None, unit: str = "") -> str:
    if val is None:
        return "-"
    return f"{val:.1f}{unit}"


def pct_diff(base: float | None, other: float | None) -> str:
    if base is None or other is None or other <= 0:
        return "-"
    diff = ((base - other) / other) * 100.0
    sign = "+" if diff > 0 else ""
    return f"{sign}{diff:.1f}%"


def short_url(url: str) -> str:
    p = urllib.parse.urlparse(url)
    path = p.path.rstrip("/")
    label = p.netloc + (path if len(path) <= 22 else path[:19] + "...")
    return label or url


def build_summary(
    browsers: dict[str, dict[str, Any]],
    urls: list[str],
    page_results: list[PageRunResult],
    multi_results: list[MultiTabResult],
) -> tuple[str, str]:
    browser_keys = list(browsers.keys())
    display_names = {"lume": "Lume", "chrome": "Chrome", "edge": "Edge", "firefox": "Firefox"}

    # Agrega medianas por (browser, url)
    by_bu: dict[tuple[str, str], dict[str, float | None]] = {}
    for b in browser_keys:
        for u in urls:
            ok_runs = [r for r in page_results if r.browser == b and r.url == u and r.ok]
            by_bu[(b, u)] = {
                "wall_load_ms": median_or_none([r.wall_load_ms for r in ok_runs]),
                "dom_ms": median_or_none([r.dom_content_loaded_ms for r in ok_runs]),
                "load_ms": median_or_none([r.page_load_ms for r in ok_runs]),
                "ram_mb": median_or_none([r.ram_settled_mb for r in ok_runs]),
                "ram_peak_mb": median_or_none([r.ram_peak_mb for r in ok_runs]),
                "procs": median_or_none([float(r.process_count) if r.process_count is not None else None for r in ok_runs]),
            }

    # Médias globais por navegador (sobre as medianas de cada URL)
    overall: dict[str, dict[str, float | None]] = {}
    for b in browser_keys:
        for metric in ("wall_load_ms", "dom_ms", "load_ms", "ram_mb", "ram_peak_mb", "procs"):
            vals = [by_bu[(b, u)][metric] for u in urls if by_bu[(b, u)][metric] is not None]
            overall.setdefault(b, {})[metric] = round(statistics.mean(vals), 1) if vals else None

    title_browsers = " vs ".join(display_names[b] for b in browser_keys)
    # Markdown
    now_str = datetime.datetime.now().strftime("%Y-%m-%d %H:%M:%S")
    md: list[str] = [
        f"# Benchmark: {title_browsers}",
        "",
        f"- **Data:** {now_str}",
        f"- **Sistema:** {platform.platform()} ({platform.machine()})",
        "- **Métrica de RAM:** Private Working Set (soma da árvore completa de processos, igual ao Gerenciador de Tarefas do Windows)",
        "- **Perfil:** Limpo/isolado a cada execução (cold cache)",
        "",
        "## Navegadores testados",
        "",
        "| Navegador | Versão | Executável |",
        "| --- | --- | --- |",
    ]
    for b, info in browsers.items():
        md.append(f"| {display_names[b]} | `{info['version']}` | `{info['path']}` |")

    md.extend([
        "",
        "## Resumo Geral (média das medianas entre as páginas)",
        "",
        "| Métrica | " + " | ".join(display_names[b] for b in browser_keys) + " |",
        "| --- | " + " | ".join("---:" for _ in browser_keys) + " |",
    ])

    summary_rows = [
        ("RAM estabilizada (1 aba)", "ram_mb", " MB"),
        ("Pico de RAM (1 aba)", "ram_peak_mb", " MB"),
        ("Processos (1 aba)", "procs", ""),
        ("Cold Start + Load", "wall_load_ms", " ms"),
        ("DOMContentLoaded", "dom_ms", " ms"),
        ("Page Load (nav)", "load_ms", " ms"),
    ]
    for label, key, unit in summary_rows:
        vals = [fmt_num(overall[b][key], unit) for b in browser_keys]
        md.append(f"| {label} | " + " | ".join(vals) + " |")

    if "lume" in overall:
        md.append("")
        md.append("### Comparativo Lume vs Concorrentes (negativo = Lume menor/mais rápido)")
        md.append("")
        for other in ("chrome", "edge", "firefox"):
            if other in overall:
                ram_d = pct_diff(overall["lume"]["ram_mb"], overall[other]["ram_mb"])
                wall_d = pct_diff(overall["lume"]["wall_load_ms"], overall[other]["wall_load_ms"])
                load_d = pct_diff(overall["lume"]["load_ms"], overall[other]["load_ms"])
                md.append(
                    f"- **Lume vs {display_names[other]}:** RAM `{ram_d}` | Cold Start+Load `{wall_d}` | Page Load `{load_d}`"
                )

    md.extend([
        "",
        "## Detalhe por Página — Uso de Memória (RAM estabilizada em MB)",
        "",
        "| Página | " + " | ".join(display_names[b] for b in browser_keys) + " |",
        "| --- | " + " | ".join("---:" for _ in browser_keys) + " |",
    ])
    for u in urls:
        vals = [fmt_num(by_bu[(b, u)]["ram_mb"], " MB") for b in browser_keys]
        md.append(f"| `{short_url(u)}` | " + " | ".join(vals) + " |")

    md.extend([
        "",
        "## Detalhe por Página — Tempo de Carregamento (Cold Start + Load / Page Load)",
        "",
        "| Página | " + " | ".join(display_names[b] for b in browser_keys) + " |",
        "| --- | " + " | ".join("---:" for _ in browser_keys) + " |",
    ])
    for u in urls:
        vals = [
            f"{fmt_num(by_bu[(b, u)]['wall_load_ms'], ' ms')} / {fmt_num(by_bu[(b, u)]['load_ms'], ' ms')}"
            for b in browser_keys
        ]
        md.append(f"| `{short_url(u)}` | " + " | ".join(vals) + " |")

    if multi_results:
        tab_n = multi_results[0].tab_count
        md.extend([
            "",
            f"## Cenário Multi-Abas ({tab_n} abas abertas simultaneamente)",
            "",
            "| Navegador | RAM Estabilizada | Pico de RAM | Processos |",
            "| --- | ---: | ---: | ---: |",
        ])
        for b in browser_keys:
            ok_m = [r for r in multi_results if r.browser == b and r.ok]
            ram_m = median_or_none([r.ram_settled_mb for r in ok_m])
            peak_m = median_or_none([r.ram_peak_mb for r in ok_m])
            proc_m = median_or_none([float(r.process_count) if r.process_count is not None else None for r in ok_m])
            md.append(
                f"| {display_names[b]} | {fmt_num(ram_m, ' MB')} | {fmt_num(peak_m, ' MB')} | {fmt_num(proc_m)} |"
            )

    md_text = "\n".join(md) + "\n"

    # Resumo compacto para o terminal
    term_lines = [
        "",
        "=" * 78,
        f"  RESUMO DO BENCHMARK — {title_browsers.upper()}",
        "=" * 78,
        f"{'Métrica':<28} " + " ".join(f"{display_names[b]:>14}" for b in browser_keys),
        "-" * 78,
    ]
    for label, key, unit in summary_rows:
        term_lines.append(
            f"{label:<28} " + " ".join(f"{fmt_num(overall[b][key], unit):>14}" for b in browser_keys)
        )
    if multi_results:
        tab_n = multi_results[0].tab_count
        vals = []
        for b in browser_keys:
            ok_m = [r for r in multi_results if r.browser == b and r.ok]
            vals.append(fmt_num(median_or_none([r.ram_settled_mb for r in ok_m]), " MB"))
        term_lines.append("-" * 78)
        term_lines.append(
            f"{f'Multi-abas ({tab_n} abas) RAM':<28} " + " ".join(f"{v:>14}" for v in vals)
        )
    term_lines.append("=" * 78)
    return "\n".join(term_lines), md_text


# ---------------------------------------------------------------------------
# CLI
# ---------------------------------------------------------------------------


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Benchmark comparativo de RAM e tempo de carregamento: Lume vs Chrome vs Edge"
    )
    parser.add_argument(
        "--urls",
        nargs="+",
        default=DEFAULT_URLS,
        help="Lista de URLs para testar (padrão: 5 sites variados)",
    )
    parser.add_argument(
        "--runs",
        type=int,
        default=3,
        help="Número de repetições por URL/navegador para calcular a mediana (padrão: 3)",
    )
    parser.add_argument(
        "--settle",
        type=float,
        default=5.0,
        help="Segundos após o carregamento para estabilizar a medição de RAM (padrão: 5.0)",
    )
    parser.add_argument(
        "--timeout",
        type=float,
        default=30.0,
        help="Timeout em segundos por página (padrão: 30.0)",
    )
    parser.add_argument(
        "--multitab-wait",
        type=float,
        default=12.0,
        help="Segundos de estabilização no teste multi-abas (padrão: 12.0)",
    )
    parser.add_argument(
        "--skip-multitab",
        action="store_true",
        help="Pula o cenário de múltiplas abas simultâneas",
    )
    parser.add_argument(
        "--browsers",
        nargs="+",
        choices=["lume", "chrome", "edge", "firefox"],
        default=["lume", "chrome", "edge", "firefox"],
        help="Quais navegadores incluir no teste",
    )
    parser.add_argument("--lume-path", type=Path, default=None, help="Caminho manual do executável do Lume")
    parser.add_argument("--chrome-path", type=Path, default=None, help="Caminho manual do chrome.exe")
    parser.add_argument("--edge-path", type=Path, default=None, help="Caminho manual do msedge.exe")
    parser.add_argument("--firefox-path", type=Path, default=None, help="Caminho manual do firefox.exe")
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=Path(__file__).resolve().parent / "results",
        help="Diretório para salvar relatórios JSON e Markdown",
    )
    return parser.parse_args()


def main() -> int:
    if sys.platform != "win32":
        print("Erro: este benchmark foi feito para Windows (Win32 Private Working Set).")
        return 1

    args = parse_args()

    candidates = {
        "lume": [args.lume_path] if args.lume_path else DEFAULT_LUME_PATHS,
        "chrome": [args.chrome_path] if args.chrome_path else DEFAULT_CHROME_PATHS,
        "edge": [args.edge_path] if args.edge_path else DEFAULT_EDGE_PATHS,
        "firefox": [args.firefox_path] if args.firefox_path else DEFAULT_FIREFOX_PATHS,
    }

    browsers: dict[str, dict[str, Any]] = {}
    for b in args.browsers:
        exe = first_existing([p for p in candidates[b] if p is not None])
        if exe is None:
            print(f"[AVISO] Executável não encontrado para '{b}'. Pulando.")
            continue
        browsers[b] = {
            "path": str(exe),
            "exe": exe,
            "version": get_file_version_win(exe, b),
        }

    if not browsers:
        print("Nenhum navegador encontrado para testar.")
        return 1

    print("\nNavegadores detectados:")
    for b, info in browsers.items():
        print(f"  - {b.upper():<6} v{info['version']}  ({info['path']})")
    print(f"\nURLs ({len(args.urls)}): {', '.join(short_url(u) for u in args.urls)}")
    print(f"Repetições por página: {args.runs} | Estabilização RAM: {args.settle}s\n")

    page_results: list[PageRunResult] = []
    # Intercala os navegadores por rodada para reduzir viés de rede/cache do SO
    for run_idx in range(1, args.runs + 1):
        print(f"--- Rodada {run_idx}/{args.runs} ---")
        for url in args.urls:
            for b, info in browsers.items():
                print(f"  [{b.upper():<6}] {short_url(url):<34} ... ", end="", flush=True)
                res = run_single_page_test(
                    browser_key=b,
                    exe_path=info["exe"],
                    url=url,
                    run_index=run_idx,
                    timeout_s=args.timeout,
                    settle_s=args.settle,
                )
                page_results.append(res)
                if res.ok:
                    print(
                        f"RAM={res.ram_settled_mb:>6.1f} MB (pico {res.ram_peak_mb:>6.1f}) | "
                        f"Cold+Load={res.wall_load_ms:>7.1f} ms | Load={fmt_num(res.page_load_ms, ' ms'):>9} | "
                        f"Procs={res.process_count}"
                    )
                else:
                    print(f"FALHOU: {res.error}")

    multi_results: list[MultiTabResult] = []
    if not args.skip_multitab and len(args.urls) > 1:
        print(f"\n--- Cenário Multi-Abas ({len(args.urls)} abas simultâneas) ---")
        for b, info in browsers.items():
            print(f"  [{b.upper():<6}] Abrindo {len(args.urls)} abas ... ", end="", flush=True)
            mres = run_multitab_test(
                browser_key=b,
                exe_path=info["exe"],
                urls=args.urls,
                run_index=1,
                wait_s=args.multitab_wait,
            )
            multi_results.append(mres)
            if mres.ok:
                print(
                    f"RAM={mres.ram_settled_mb:>6.1f} MB (pico {mres.ram_peak_mb:>6.1f}) | "
                    f"Procs={mres.process_count}"
                )
            else:
                print(f"FALHOU: {mres.error}")

    term_summary, md_report = build_summary(browsers, args.urls, page_results, multi_results)
    print(term_summary)

    args.out_dir.mkdir(parents=True, exist_ok=True)
    stamp = datetime.datetime.now().strftime("%Y%m%d_%H%M%S")
    json_path = args.out_dir / f"benchmark_{stamp}.json"
    md_path = args.out_dir / f"benchmark_{stamp}.md"

    payload = {
        "timestamp": stamp,
        "system": platform.platform(),
        "browsers": {k: {"path": v["path"], "version": v["version"]} for k, v in browsers.items()},
        "urls": args.urls,
        "runs": args.runs,
        "settle_s": args.settle,
        "page_results": [asdict(r) for r in page_results],
        "multitab_results": [asdict(r) for r in multi_results],
    }
    json_path.write_text(json.dumps(payload, indent=2, ensure_ascii=False), encoding="utf-8")
    md_path.write_text(md_report, encoding="utf-8")

    print(f"\nRelatórios salvos em:")
    print(f"  - Markdown: {md_path}")
    print(f"  - JSON:     {json_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
