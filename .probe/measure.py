import tomllib, os, subprocess, sys, time, shutil, tempfile
exe = os.path.abspath(sys.argv[1]); root = sys.argv[2]; names = sys.argv[3:]
def best(cmd, env=None):
    t = 1e9; out = None
    for _ in range(3):
        a = time.perf_counter()
        r = subprocess.run(cmd, capture_output=True, env=env)
        t = min(t, time.perf_counter() - a)
        out = (r.returncode, r.stdout)
    return t * 1000, out
print("| program | built exe ms | run tier=auto ms | run tier=1 ms | baseline code B | optimised code B | exe B | same output |")
print("|---|---|---|---|---|---|---|---|")
for n in names:
    src = os.path.join(root, "bench", "programs", n, "pelago.pel")
    d = tempfile.mkdtemp(); out = os.path.join(d, "p.exe")
    toml = os.path.join(root, "bench", "programs", n, "sizes.toml")
    if os.path.exists(toml):
        text = open(src).read()
        for old, new in tomllib.load(open(toml, "rb")).get("large", {}).get("replace", []):
            text = text.replace(old, new)
        src = os.path.join(d, "large.pel"); open(src, "w").write(text)
    subprocess.run([exe, "build", "-o", out, src], check=True, capture_output=True)
    a, oa = best([out])
    b, ob = best([exe, "run", "--tier=auto", src])
    c, oc = best([exe, "run", "--tier=1", src])
    dump = os.path.join(d, "dump"); os.mkdir(dump)
    subprocess.run([exe, "run", "--tier=auto", src], capture_output=True, env=dict(os.environ, PELAGO_JIT_DUMP=dump))
    first, last = {}, {}
    for f in sorted(os.listdir(dump), key=lambda f: int(f.split("-")[0], 16)):
        fn = f.split("-", 1)[1]; s = os.path.getsize(os.path.join(dump, f))
        if fn in first or "$osr" in fn: last[fn] = s
        else: first[fn] = s
    t1 = sum(first.values()); t2 = sum(last.values())
    print(f"| {n} | {a:.0f} | {b:.0f} | {c:.0f} | {t1} | {t2}  | {os.path.getsize(out)} | {oa == ob == oc} |", flush=True)
    shutil.rmtree(d)
