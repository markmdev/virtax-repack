import json
import os
import secrets
import socket
import sqlite3

if os.stat("/data").st_dev == os.stat("/").st_dev:
    raise SystemExit("missing data disk")
db = sqlite3.connect("/data/ledger")
if db.execute("pragma journal_mode=wal").fetchone()[0] != "wal":
    raise SystemExit("WAL unavailable")
db.execute("pragma synchronous=FULL")
db.execute("pragma wal_autocheckpoint=0")
db.execute("create table if not exists tx (id integer primary key, amount integer not null) strict")
marker = secrets.token_hex(16)
path = "/data/pattern"
if not os.path.exists(path):
    with open(path, "wb") as f:
        f.write(b"A" * 65536)
        f.flush()
        os.fsync(f.fileno())
listener = socket.socket(socket.AF_UNIX)
listener.bind("\0ledger")
listener.listen()
while True:
    conn, _ = listener.accept()
    with conn:
        cmd = json.loads(conn.recv(4096))
        if cmd:
            with db:
                db.execute("insert into tx (id, amount) values (?, ?)", cmd[:2])
            with open(path, "r+b") as f:
                f.write(bytes([cmd[2]]) * 65536)
                f.flush()
                os.fsync(f.fileno())
            if cmd[0] % 8 == 0:
                db.execute("pragma wal_checkpoint(truncate)")
        with open(path, "rb") as f:
            data = f.read()
        result = {
            "marker": marker,
            "pid": os.getpid(),
            "pattern": data[0],
            "exact": data == data[:1] * 65536,
            "rows": db.execute("select id, amount from tx order by id").fetchall(),
            "integrity": db.execute("pragma integrity_check").fetchone()[0],
        }
        conn.sendall(json.dumps(result).encode())
