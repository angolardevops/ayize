# Mede o RSS de um servidor com N ligações keep-alive inactivas (cada uma fez um pedido).
# uso: python3 -I idle_rss.py N porta nome -- comando...
#   ex.: AYIZE_BENCH_WORKERS=4 python3 -I idle_rss.py 10000 18431 ayize -- ayize run idle_hello.az
#        python3 -I idle_rss.py 10000 18432 go -- sh -c 'exec ./go_server $AYIZE_BENCH_ADDR'
# O servidor recebe a morada em AYIZE_BENCH_ADDR. Mede o pico de RSS (ru_maxrss via wait4).
import socket, subprocess, sys, time, os, struct, signal
n, port, name = int(sys.argv[1]), int(sys.argv[2]), sys.argv[3]
cmd = sys.argv[sys.argv.index("--") + 1:]
env = dict(os.environ, AYIZE_BENCH_ADDR=f"127.0.0.1:{port}")
p = subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
def rss():
    return int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(p.pid)]).strip()) / 1024
for _ in range(200):
    try:
        socket.create_connection(("127.0.0.1", port), timeout=1).close(); break
    except OSError: time.sleep(0.05)
time.sleep(0.5)
base = rss()
socks, fails = [], 0
req = b"GET / HTTP/1.1\r\nHost: x\r\n\r\n"
for i in range(n):
    try:
        s = socket.create_connection(("127.0.0.1", port), timeout=10)
        s.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, struct.pack("ii", 1, 0))  # fecho por RST: sem TIME_WAIT
        s.sendall(req)
        d = b""
        while b"hello" not in d:
            x = s.recv(4096)
            if not x: raise OSError("closed")
            d += x
        socks.append(s)
    except OSError:
        fails += 1
time.sleep(3)
held = rss()
# confirmar que continuam abertas: um pedido numa amostra
alive = 0
for s in socks[:: max(1, len(socks) // 50)]:
    try:
        s.sendall(req); s.settimeout(5)
        if b"hello" in s.recv(4096): alive += 1
    except OSError: pass
os.kill(p.pid, signal.SIGKILL)
_, _, ru = os.wait4(p.pid, 0)
peak = ru.ru_maxrss / (1024 * 1024)  # bytes no macOS
for s in socks: s.close()
print(f"{name}: {len(socks)} inactivas, falhas {fails}, amostra viva {alive}/{len(socks[:: max(1, len(socks) // 50)])} | "
      f"rss arranque {base:.1f} MiB, rss com ligações {held:.1f} MiB, pico {peak:.1f} MiB", flush=True)
