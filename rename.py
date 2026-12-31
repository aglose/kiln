import ctypes, os, statistics, time
libc = ctypes.CDLL(None, use_errno=True)
data = os.urandom(1 << 20)
def once(size, swap):
    with open("new", "wb") as f:
        for _ in range(size): f.write(data)
    t = time.perf_counter()
    if swap:
        if libc.renameat2(-100, b"new", -100, b"apk", 2): raise OSError(ctypes.get_errno())
        fd = os.open("apk", os.O_RDWR)
        os.unlink("new")
    else:
        os.replace("new", "apk")
    t = (time.perf_counter() - t) * 1000
    if swap: os.close(fd)
    time.sleep(1)
    return t
for size in (50, 175):
    once(size, False) if os.path.exists("apk") else open("apk", "wb").close()
    out = {False: [], True: []}
    for i in range(6):
        for swap in ((False, True) if i % 2 == 0 else (True, False)): out[swap].append(once(size, swap))
    for swap, v in out.items():
        print(f"@@ {size} MB {'swap' if swap else 'rename'} median {statistics.median(v):.1f} ms all {[round(x, 1) for x in v]}")
