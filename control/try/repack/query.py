import socket
import sys
import time

s = socket.socket(socket.AF_UNIX)
for attempt in range(100):
    try:
        s.connect("\0ledger")
        break
    except ConnectionRefusedError:
        time.sleep(0.05)
else:
    raise RuntimeError("ledger unavailable")
s.sendall(sys.argv[1].encode())
print(s.recv(65536).decode())
