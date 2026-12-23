"""Checks that the optimised native code of `std.p256` and `std.rsa` does the same thing for every secret.

python3 ct_native.py <pelago> [x86-64|aarch64]

Name cases after the architecture to run only those; `rsa` takes many minutes. It builds constant_time.pel and runs each case with two different secrets, then compares the whole traces: every
instruction and data address under Valgrind on x86-64, every instruction address under QEMU for AArch64. The
`leak` case must differ, or the check sees nothing."""

import hashlib
import pathlib
import subprocess
import sys
import tempfile

HERE = pathlib.Path(__file__).parent


def trace(command, log):
    """The digest and length of what the tracer writes to the pipe at `log`."""
    digest, lines = hashlib.sha256(), 0
    child = subprocess.Popen(command, stdout=subprocess.DEVNULL, pass_fds=(log[1],))
    import os

    os.close(log[1])
    with os.fdopen(log[0], "rb", 1 << 20) as pipe:
        rest = b""
        while chunk := pipe.read(1 << 20):
            chunk = rest + chunk
            cut = chunk.rfind(b"\n") + 1
            rest, chunk = chunk[cut:], chunk[:cut]
            # Valgrind's own messages carry its process id.
            if b"==" in chunk:
                chunk = b"".join(l for l in chunk.splitlines(True) if not l.startswith(b"=="))
            # QEMU also prints where it put its translation; only the program's own address is comparable.
            if chunk.startswith(b"Trace"):
                chunk = b"".join(l.split(b"/")[1] + b"\n" for l in chunk.splitlines())
            digest.update(chunk)
            lines += chunk.count(b"\n")
    if child.wait() != 0:
        sys.exit(f"{command} failed")
    return digest.hexdigest(), lines


def main():
    import os

    pelago = sys.argv[1]
    arch = sys.argv[2] if len(sys.argv) > 2 else "x86-64"
    with tempfile.TemporaryDirectory() as out:
        exe = f"{out}/ct"
        flags = ["--arch=aarch64"] if arch == "aarch64" else []
        subprocess.run([pelago, "build", *flags, "-o", exe, str(HERE / "constant_time.pel")], check=True)
        bad = False
        for mode in sys.argv[3:] or ["leak", "public", "shared", "sign", "rsa"]:
            seen = []
            for which in "ab":
                log = os.pipe()
                if arch == "aarch64":
                    command = ["qemu-aarch64", "-one-insn-per-tb", "-d", "exec,nochain", "-D", f"/dev/fd/{log[1]}"]
                else:
                    command = ["valgrind", "--tool=lackey", "--trace-mem=yes", f"--log-fd={log[1]}"]
                seen.append(trace([*command, exe, mode, which], log))
            same = seen[0] == seen[1]
            expected = mode != "leak"
            # QEMU sees no data addresses, so it cannot see the table lookup.
            if arch == "aarch64" and mode == "leak":
                expected = True
            bad |= same != expected
            print(f"{arch} {mode}: {'same' if same else 'DIFFERENT'} ({seen[0][1]} / {seen[1][1]} lines)")
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
