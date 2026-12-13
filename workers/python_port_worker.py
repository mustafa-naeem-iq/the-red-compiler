import hashlib
import importlib.util
import json
import os
import re
import struct
import sys
import time

custom_handler = None
if len(sys.argv) > 1 and os.path.exists(sys.argv[1]):
    spec = importlib.util.spec_from_file_location("port_user_handler", sys.argv[1])
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    custom_handler = getattr(mod, "handle_port_op", None)


def read_exact(buf_io, n):
    chunks = []
    rem = n
    while rem > 0:
        b = buf_io.read(rem)
        if not b:
            return None
        chunks.append(b)
        rem -= len(b)
    return b"".join(chunks)


def main():
    stdin_bin = sys.stdin.buffer
    stdout_bin = sys.stdout.buffer

    while True:
        hdr = read_exact(stdin_bin, 4)
        if hdr is None:
            break
        (length,) = struct.unpack("<I", hdr)
        raw = read_exact(stdin_bin, length)
        if raw is None:
            break

        try:
            req = json.loads(raw.decode("utf-8"))
            op = req.get("op")
            payload = req.get("payload")

            if op == "ping":
                val = {"pong": payload, "pid": os.getpid(), "python": sys.version.split()[0]}
            elif op == "sha256":
                val = hashlib.sha256(str(payload).encode("utf-8")).hexdigest()
            elif op == "regex_match":
                m = re.search(str(payload.get("pattern", "")), str(payload.get("text", "")))
                val = list(m.groups()) if m else []
            elif op == "sleep_ms":
                time.sleep(float(payload) / 1000.0)
                val = {"slept_ms": payload}
            elif op == "hang":
                while True:
                    time.sleep(1.0)
            elif op == "crash":
                os._exit(int(payload) if isinstance(payload, int) else 99)
            elif custom_handler is not None:
                val = custom_handler(op, payload)
            else:
                raise RuntimeError(f"unknown op: {op}")

            resp = {"ok": True, "value": val}
        except Exception as exc:
            resp = {"ok": False, "error": f"{type(exc).__name__}: {exc}"}

        out = json.dumps(resp).encode("utf-8")
        stdout_bin.write(struct.pack("<I", len(out)))
        stdout_bin.write(out)
        stdout_bin.flush()


if __name__ == "__main__":
    main()
