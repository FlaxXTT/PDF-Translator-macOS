"""Exercise the installed Windows build against a loopback-only translation fixture."""

import argparse
import json
from io import BytesIO
import os
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import tempfile
from threading import Thread
import time
from urllib.parse import quote
from urllib.request import Request, urlopen
from zipfile import ZipFile

TOKEN = "fixture-token"


def eventually(read, predicate=bool, seconds=40):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        try:
            value = read()
            if predicate(value):
                return value
        except (OSError, ValueError):
            pass
        time.sleep(0.25)
    raise AssertionError(f"Timed out waiting for {read}")


class Provider(BaseHTTPRequestHandler):
    requests = 0

    def do_POST(self):
        assert self.path == "/v1/chat/completions", self.path
        assert self.headers.get("Authorization") == f"Bearer {TOKEN}"
        payload = json.loads(
            self.rfile.read(int(self.headers["Content-Length"]))
        )
        prompt = payload["messages"][-1]["content"]
        if "Input:\n\n" in prompt:
            Provider.requests += 1
            content = prompt.split("Input:\n\n", 1)[1].replace("water", "liquid")
        else:
            content = "OK"
        data = json.dumps({"choices": [{"message": {"content": content}, "finish_reason": "stop"}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *_args):
        pass


def write_pdf(pdf):
    lines = [
        "A study of water temperature",
        "An experiment examined how water changes temperature.",
        "The measured results were consistent across all sample groups.",
        "Our methods can support additional testing in future studies.",
        "The full procedure was repeated for each sample in the experiment.",
    ]
    stream = b"BT /F1 13 Tf 20 TL 65 710 Td\n" + b"\nT*\n".join(
        f"({line}) Tj".encode() for line in lines
    ) + b"\nET\n"
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>",
        b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >>",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
        f"<< /Length {len(stream)} >>\nstream\n".encode() + stream + b"endstream",
    ]
    data = b"%PDF-1.4\n"
    offsets = []
    for index, obj in enumerate(objects, 1):
        offsets.append(len(data))
        data += f"{index} 0 obj\n".encode() + obj + b"\nendobj\n"
    xref = len(data)
    data += b"xref\n0 6\n0000000000 65535 f \n"
    data += b"".join(f"{offset:010d} 00000 n \n".encode() for offset in offsets)
    data += f"trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode()
    pdf.write_bytes(data)


def api(base, path, data=None, raw=False, extra=(), timeout=10):
    headers = {"x-hermeneuein": "1", **dict(extra)}
    if data is not None and not isinstance(data, bytes):
        data = json.dumps(data).encode()
        headers["Content-Type"] = "application/json"
    with urlopen(Request(base + path, data=data, headers=headers), timeout=timeout) as reply:
        body = reply.read()
        return body if raw else json.loads(body) if body else None


def open_request(data_dir, pdf, key):
    queue = data_dir / "zotero-open"
    queue.mkdir(exist_ok=True)
    time_ms = time.time_ns() // 1_000_000
    path = queue / f"{time_ms}-{key}.json"
    path.write_text(json.dumps({
        "lib_key": f"u/{key}", "item_key": key, "title": "Unicode PDF",
        "file_name": pdf.name, "path": str(pdf),
    }), encoding="utf-8")


def run(app, xpi):
    with tempfile.TemporaryDirectory(prefix="pdf-translator-tests-") as folder:
        folder = Path(folder)
        data = folder / "current-user"
        data.mkdir()
        pdf = folder / "论文 测试.pdf"
        write_pdf(pdf)
        env = {**os.environ, "HERMENEUEIN_DATA": str(data), "HERMENEUEIN_NO_OPEN": "1"}
        provider = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
        Thread(target=provider.serve_forever, daemon=True).start()
        processes = []

        def launch(mode):
            process = subprocess.Popen([str(app), mode], env=env)
            processes.append(process)
            return process

        def endpoint(process):
            def read():
                bridge = json.loads((data / "bridge.json").read_bytes())
                assert process.poll() is None, f"Application exited: {process.returncode}"
                if bridge["pid"] == process.pid and api(bridge["url"], "/api/state"):
                    return bridge["url"]
            return eventually(read)

        try:
            # Diagnostic mode exercises the same shipped backend as the WebView2 window.
            server = launch("--browser")
            base = endpoint(server)
            assert api(base, "/api/zotero/reader-layout")["translation_margin"] == 33
            api(base, "/api/zotero/reader-layout", {"translation_margin": 70, "annotation_dock": "right"})
            assert api(base, "/api/zotero/plugin-package", raw=True) == xpi.read_bytes()
            with ZipFile(xpi) as bundle:
                manifest = json.loads(bundle.read("manifest.json"))
                assert manifest["applications"]["zotero"]["id"] == "pdf-translator@hermeneuein.app"
            profile = {"name": "Windows smoke", "url": f"http://127.0.0.1:{provider.server_port}/v1",
                       "model": "fixture", "key": TOKEN}
            api(base, "/api/profiles", profile)
            api(base, "/api/service", profile)
            state = api(base, "/api/state")
            upload = api(base, "/api/documents/upload", pdf.read_bytes(),
                         extra={"x-filename": quote(pdf.name), "Content-Type": "application/pdf"})
            assert upload["name"] == pdf.name
            second = api(base, "/api/documents/upload", pdf.read_bytes(),
                         extra={"x-filename": quote("第二篇 论文.pdf"), "Content-Type": "application/pdf"})
            options = {**state["settings"], "to": "fr", "glossary": False, "alternate": True}
            api(base, "/api/jobs", {"document_ids": [upload["id"], second["id"]], "options": options})
            state = eventually(lambda: api(base, "/api/state"),
                               lambda state: state["job"]["status"] not in {"translating", "cancelling"}, 150)
            assert state["job"]["status"] == "completed", state["job"]
            assert Provider.requests > 0, "Translation never reached the simulated provider"
            for kind in ("mono", "dual"):
                assert api(base, f"/api/files/{upload['id']}/{kind}", raw=True).startswith(b"%PDF-")
            with ZipFile(BytesIO(api(base, "/api/archives/dual", raw=True))) as archive:
                assert len(archive.namelist()) == 2, archive.namelist()
            server.terminate()
            server.wait(10)
            (data / "bridge.json").unlink(missing_ok=True)

            # A bridge request must survive an old bridge.json and still open the right PDF.
            (data / "bridge.json").write_text('{"pid":0,"url":"http://127.0.0.1:1"}', encoding="ascii")
            open_request(data, pdf, "COLDTEST")
            desktop = launch("--zotero-open")
            base = endpoint(desktop)
            layout = api(base, "/api/zotero/reader-layout")
            assert layout["translation_margin"] == 70 and layout["annotation_dock"] == "right", layout
            assert api(base, "/api/state")["active_service"] == profile["name"]
            assert api(base, "/api/service/check", {})["connected"]
            # The web client can consume the queue before this script. The PDF route proves delivery either way.
            api(base, "/api/zotero/pending")
            assert api(base, f"/api/zotero/pdf/{quote('u/COLDTEST', safe='')}", raw=True).startswith(b"%PDF-")

            open_request(data, pdf, "WARMTEST")
            helper = launch("--zotero-open")
            assert helper.wait(18) == 0, "Warm launch did not reuse the window"
            assert desktop.poll() is None
            api(base, "/api/zotero/pending")
            assert api(base, f"/api/zotero/pdf/{quote('u/WARMTEST', safe='')}", raw=True).startswith(b"%PDF-")
        finally:
            for process in reversed(processes):
                if process.poll() is None:
                    process.terminate()
                    process.wait(10)
            provider.shutdown()
            provider.server_close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("app", type=Path)
    parser.add_argument("xpi", type=Path)
    args = parser.parse_args()
    run(args.app.resolve(), args.xpi.resolve())
