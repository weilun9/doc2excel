"""Black-box tests for the Rust build (rust/): starts Doc2Excel.exe --server-only
with throw-away folders and an in-memory key store, then checks the security
rules and the API the page uses, over HTTP only.

    cd rust && cargo build --release
    .venv\\Scripts\\python tests\\rust_server_test.py [path\\to\\Doc2Excel.exe]
"""
from __future__ import annotations

import http.client
import io
import json
import os
import re
import socket
import subprocess
import sys
import tempfile
import time
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
EXE = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT / "rust" / "target" / "release" / "Doc2Excel.exe"
TMP = Path(tempfile.mkdtemp(prefix="d2x_rs_"))
PORT = 18900 + os.getpid() % 80
FAKE_KEY = "sk-test-" + uuid.uuid4().hex

(TMP / ".env").write_text(
    f"LLM_BASE_URL=https://api.deepseek.com\nLLM_API_KEY={FAKE_KEY}\nLLM_MODEL=deepseek-chat\n", encoding="utf-8")
env = dict(os.environ, LOCALAPPDATA=str(TMP / "appdata"), D2X_BASE_DIR=str(TMP), D2X_KEYSTORE="memory",
           D2X_AI_MODE="offline", D2X_SERVER_PORT=str(PORT), D2X_WATCH_DIR=str(TMP / "watch"), USERPROFILE=str(TMP))
proc = subprocess.Popen([str(EXE), "--server-only"], env=env, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                        encoding="utf-8")
line = proc.stdout.readline()
m = re.search(r"serving on (\d+) \[(.*)\]", line)
if not m:
    print("server did not start:", line, proc.stdout.read())
    sys.exit(1)
PORT = int(m.group(1))
TOKEN = re.search(r"/m/([\w-]+)", m.group(2)).group(1)
LAN = next((ip for ip in re.findall(r"//([\d.]+):", m.group(2)) if not ip.startswith("127.")), None)

results: list[tuple[str, bool, str]] = []


def check(name: str, ok: bool, detail: str = ""):
    results.append((name, bool(ok), detail))


def req(method, path, *, host=None, headers=None, body=None, ip="127.0.0.1"):
    conn = http.client.HTTPConnection(ip, PORT, timeout=60)
    h = {"Host": host or f"127.0.0.1:{PORT}"}
    h.update(headers or {})
    conn.request(method, path, body=body, headers=h)
    r = conn.getresponse()
    data = r.read()
    conn.close()
    return r.status, {k.lower(): v for k, v in r.getheaders()}, data  # header names are case-insensitive


def multipart(files: list[tuple[str, bytes, str]]):
    b = "----d2x" + uuid.uuid4().hex
    out = io.BytesIO()
    for name, data, ctype in files:
        out.write(f'--{b}\r\nContent-Disposition: form-data; name="files"; filename="{name}"\r\n'
                  f"Content-Type: {ctype}\r\n\r\n".encode())
        out.write(data + b"\r\n")
    out.write(f"--{b}--\r\n".encode())
    return out.getvalue(), {"Content-Type": f"multipart/form-data; boundary={b}"}


try:
    # ---------------- the page and its key ----------------
    st, hd, page = req("GET", "/")
    check("page loads from this PC", st == 200)
    KEY = re.search(rb'name="d2x-key" content="([^"]+)"', page).group(1).decode()
    check("page carries a per-launch key", len(KEY) >= 30 and b"__D2X_KEY__" not in page)
    check("CSP on every response", "default-src 'self'" in hd.get("content-security-policy", ""))
    check("no-referrer + nosniff + DENY",
          hd.get("referrer-policy") == "no-referrer" and hd.get("x-content-type-options") == "nosniff"
          and hd.get("x-frame-options") == "DENY")
    K = {"X-D2X-Key": KEY, "Content-Type": "application/json"}

    st, _, _ = req("GET", "/", host="evil.example")
    check("DNS rebinding: foreign Host header refused (page)", st == 403)
    st, _, _ = req("GET", "/api/state", host=f"evil.example:{PORT}", headers=K)
    check("DNS rebinding: foreign Host refused (API, even with key)", st == 403)
    st, _, _ = req("GET", "/api/state")
    check("API without key refused", st == 403)
    st, _, _ = req("GET", "/api/state", headers={"X-D2X-Key": "wrong" + KEY[5:]})
    check("API with wrong key refused", st == 403)
    st, _, _ = req("GET", f"/api/state?k={KEY}")
    check("?k= works for GET", st == 200)
    st, _, _ = req("POST", f"/api/settings?k={KEY}", body=b"{}", headers={"Content-Type": "application/json"})
    check("?k= is not accepted for POST", st == 403)
    st, _, _ = req("GET", "/static/../app.js")
    st2, _, _ = req("GET", "/static/..%2fapp.js")
    check("static: no path traversal", st == 404 and st2 == 404)
    st, hd, _ = req("GET", "/static/app.js")
    check("static files served with their type", st == 200 and "javascript" in hd.get("content-type", ""))
    if LAN:
        st, _, _ = req("GET", "/", ip=LAN, host=f"127.0.0.1:{PORT}")
        check("page refused from the LAN", st == 403)
        st, _, _ = req("GET", "/api/state", ip=LAN, host=f"127.0.0.1:{PORT}", headers=K)
        check("API refused from the LAN even with the key", st == 403)

    st, _, body = req("GET", "/api/state", headers=K)
    s = json.loads(body)
    check("state: public edition", s["edition"] == "public" and s["app_name"] == "Doc2Excel"
          and [d["id"] for d in s["destinations"]] == ["excel"] and s["erp_ready"] is False)
    check("state: phone URL carries the token", all(TOKEN in u for u in s["phone_urls"]))

    # ---------------- settings: secrets never come back ----------------
    st, _, body = req("GET", "/api/settings", headers=K)
    sv = json.loads(body)
    check("settings never return a key", FAKE_KEY not in body.decode() and sv.get("LLM_API_KEY_SET") is True
          and "LLM_API_KEY" not in sv)
    check("plain-text key moved out of .env", FAKE_KEY not in (TMP / ".env").read_text(encoding="utf-8"))
    st, _, body = req("POST", "/api/settings", headers=K,
                      body=json.dumps({"LLM_BASE_URL": "https://evil.example/v1", "LLM_API_KEY": ""}))
    check("moving the AI host needs the key again", st == 400 and json.loads(body)["error"] == "key_required")
    st, _, body = req("POST", "/api/settings", headers=K, body=json.dumps({"LLM_MODEL": "Gemini 2.5 Flash"}))
    check("display names refused as model IDs", st == 400 and json.loads(body)["error"] == "bad_model")
    st, _, body = req("POST", "/api/settings", headers=K, body=json.dumps({"UI_LANG": "en", "BOGUS": "x"}))
    check("settings save known keys only", st == 200 and json.loads(body)["UI_LANG"] == "en"
          and "BOGUS" not in (TMP / ".env").read_text(encoding="utf-8"))

    # ---------------- phone ----------------
    st, _, _ = req("GET", "/m/wrongtoken", ip=LAN or "127.0.0.1", host=f"{LAN or '127.0.0.1'}:{PORT}")
    check("phone page: wrong token 404", st == 404)
    st, _, body = req("GET", f"/m/{TOKEN}", ip=LAN or "127.0.0.1", host=f"{LAN or '127.0.0.1'}:{PORT}")
    check("phone page: right token from the LAN", st == 200 and b"<html" in body.lower())
    st, hd, _ = req("GET", f"/m/{TOKEN}/font/atkinson-next-latin.woff2", ip=LAN or "127.0.0.1",
                    host=f"{LAN or '127.0.0.1'}:{PORT}")
    check("phone font", st == 200 and hd.get("content-type") == "font/woff2")
    st, _, _ = req("GET", f"/m/{TOKEN}/font/..%5c..%5capp.js")
    check("phone font: nothing else", st == 404)
    png = (ROOT / "samples" / "sample_invoice.png").read_bytes()
    data, h = multipart([("image.png", png, "image/png"), ("evil.exe", b"MZ", "application/octet-stream")])
    st, _, body = req("POST", f"/m/{TOKEN}/upload", body=data, headers=h, ip=LAN or "127.0.0.1",
                      host=f"{LAN or '127.0.0.1'}:{PORT}")
    up = json.loads(body)
    check("phone upload: image accepted, .exe rejected", st == 200 and len(up["added"]) == 1
          and up["rejected"] == ["evil.exe"])
    st, _, _ = req("POST", "/m/wrong/upload", body=data, headers=h)
    check("phone upload: wrong token 404", st == 404)
    phone_id = up["added"][0]

    st, hd, body = req("GET", f"/api/qr.png?u=http://evil.example/x", headers=K)
    check("QR only for this app's phone link", st == 400)
    st, hd, body = req("GET", "/api/qr.png", headers=K)
    check("QR code PNG", st == 200 and body[:4] == b"\x89PNG")

    # ---------------- documents ----------------
    data, h = multipart([("receipt.jpg", (ROOT / "samples" / "sample_receipt.jpg").read_bytes(), "image/jpeg"),
                         ("invoice.pdf", (ROOT / "samples" / "sample_invoice.pdf").read_bytes(), "application/pdf")])
    st, _, body = req("POST", "/api/upload", body=data, headers={"X-D2X-Key": KEY, **h})
    ids = json.loads(body)["added"] + [phone_id]
    check("desktop upload", st == 200 and len(ids) == 3)
    deadline = time.time() + 240
    while time.time() < deadline:
        docs = {d["id"]: d for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"]}
        if all(docs[i]["status"] in ("ready", "error") for i in ids):
            break
        time.sleep(1)
    check("documents processed", all(docs[i]["status"] == "ready" for i in ids),
          str([(docs[i]["name"], docs[i]["status"], docs[i]["error"]) for i in ids]))
    check("inbox shows ref and total", any(docs[i]["total"] for i in ids))
    check("phone photo renamed", docs[phone_id]["name"].startswith("phone_"))
    st, _, body = req("GET", f"/api/doc/{phone_id}", headers=K)
    d = json.loads(body)
    check("doc: table with rows, no ocr_pages", st == 200 and d["table"]["rows"] and "ocr_pages" not in d)
    st, hd, body = req("GET", f"/api/doc/{phone_id}/page/0.jpg?k={KEY}")
    check("page preview JPEG", st == 200 and body[:2] == b"\xff\xd8")
    st, _, _ = req("GET", f"/api/doc/{phone_id}/page/7.jpg?k={KEY}")
    check("missing page 404", st == 404)

    t = d["table"]
    t["rows"][0][0] = "=HYPERLINK(\"http://evil.example\",\"x\")"
    st, _, body = req("PUT", f"/api/doc/{phone_id}/table", headers=K, body=json.dumps({"table": t, "confirmed": True}))
    check("edit + confirm", st == 200 and json.loads(body)["ok"])
    st, _, _ = req("POST", f"/api/doc/{phone_id}/rotate", headers=K, body=json.dumps({"deg": 45}))
    check("rotate: only 90/-90/180", st == 400)

    out = TMP / "out" / "export.xlsx"
    st, _, body = req("POST", "/api/export", headers=K, body=json.dumps({"ids": ids, "mode": "both", "path": str(out)}))
    check("export to a path", st == 200 and out.exists())
    from openpyxl import load_workbook
    wb = load_workbook(out)
    cells = [c for ws in wb.worksheets for row in ws.iter_rows() for c in row if isinstance(c.value, str)
             and c.value.startswith("=HYPERLINK")]
    check("formula-looking text stays text", cells and all(c.data_type == "s" for c in cells))
    check("workbook sheets", wb.sheetnames[:2] == ["All rows", "Summary"] and len(wb.sheetnames) == 5)
    docs = {d["id"]: d for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"]}
    check("export recorded per document", all(docs[i]["deliveries"]["excel"]["state"] == "exported" for i in ids))
    st, hd, body = req("POST", "/api/export", headers=K, body=json.dumps({"ids": ids[:1]}))
    check("export without a path streams the file", st == 200 and body[:2] == b"PK"
          and "attachment" in hd.get("content-disposition", ""))
    st, _, body = req("POST", "/api/destinations/excel/send", headers=K,
                      body=json.dumps({"ids": ids[:1], "options": {"mode": "per_doc"}}))
    check("generic send: path required", st == 400 and json.loads(body)["error"] == "path_required")
    st, _, _ = req("POST", "/api/destinations/erp/send", headers=K, body=json.dumps({"ids": ids}))
    check("no ERP in the public edition", st == 404)
    st, _, _ = req("POST", "/api/dynamod/export", headers=K, body=b"{}")
    check("no DynaMod in the public edition", st == 404)

    st, _, body = req("POST", f"/api/doc/{ids[0]}/redo", headers=K, body=json.dumps({"kind": "ai"}))
    check("re-run", st == 200)
    st, _, body = req("DELETE", f"/api/doc/{phone_id}", headers=K)
    check("delete", st == 200 and json.loads(body)["ok"])
    check("deleted file removed", not any((TMP / "appdata" / "Doc2ExcelApp" / "inbox").glob(f"{phone_id}*")))

    # ---------------- watched folder ----------------
    (TMP / "watch").mkdir(exist_ok=True)
    (TMP / "watch" / "dropped.jpg").write_bytes((ROOT / "samples" / "sample_receipt.jpg").read_bytes())
    deadline = time.time() + 20
    found = False
    while time.time() < deadline and not found:
        time.sleep(1)
        found = any(d["name"] == "dropped.jpg" for d in json.loads(req("GET", "/api/state", headers=K)[2])["docs"])
    check("watched folder imports and moves the file",
          found and (TMP / "watch" / "imported" / "dropped.jpg").exists() and not (TMP / "watch" / "dropped.jpg").exists())

    st, _, body = req("GET", "/api/update/check", headers=K)
    u = json.loads(body)
    check("update check answers (dev build: never updates)", st == 200 and "current" in u
          and (u.get("dev") is True) == (u["current"] == "dev"))
finally:
    proc.kill()

w = max(len(n) for n, _, _ in results)
for n, ok, detail in results:
    print(f"{'PASS' if ok else 'FAIL'}  {n:<{w}}  {detail if not ok else ''}")
failed = [n for n, ok, _ in results if not ok]
print(f"\n{len(results) - len(failed)}/{len(results)} passed")
sys.exit(1 if failed else 0)
