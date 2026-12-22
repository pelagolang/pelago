import subprocess, time, os, sys, platform
exe = ".exe" if os.name == "nt" else ""
P = os.path.abspath("target/release/pelago" + exe)
rows = [(r, f"bench/programs/{r}/pelago.pel") for r in "bintrees strsplit strbuild mapwork knucleotide resultpath lexer lru graph".split()]
rows += [(n, f".probe/{n}.pel") for n in ("thr", "frag", "big")]
print(platform.system(), platform.machine(), "cpus", os.cpu_count())
for name, src in rows:
    line = name
    for h in ("asm", "pelago"):
        out = os.path.abspath(f"m-{name}-{h}{exe}")
        b = subprocess.run([P, "build", f"--heap={h}", "-o", out, src], capture_output=True, text=True)
        if b.returncode:
            line += f" | {h} build failed {b.stderr[:200]}"
            continue
        best = 1e9
        for _ in range(9):
            s = time.perf_counter()
            try:
                r = subprocess.run([out], stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, timeout=60)
            except subprocess.TimeoutExpired:
                best = None
                break
            if r.returncode:
                best = None
                line += f" | {h} rc={r.returncode} {r.stderr[:100]}"
                break
            best = min(best, time.perf_counter() - s)
        line += f" | {h} {best*1000:.1f} ms {os.path.getsize(out)} B" if best else f" | {h} failed"
    print("ROW", line, flush=True)
