"""Drive an interactive Claude Code session inside a pseudo-terminal while
asciinema records it, playing the part of the person at the keyboard:
accept the folder-trust prompt, type the question, wait until Claude has
finished (no output for a while), then /exit.

    python3 drive.py <cast-file> <prompt> -- <command...>
"""

import os
import pty
import select
import sys
import time

cast, prompt = sys.argv[1], sys.argv[2]
cmd = sys.argv[sys.argv.index("--") + 1 :]
# Narrow and tall, so the terminal fills the left of a 16:9 frame with
# text large enough to read; the page takes the right.
COLS, ROWS = 64, 40

pid, fd = pty.fork()
if pid == 0:
    os.environ["COLUMNS"], os.environ["LINES"] = str(COLS), str(ROWS)
    os.execvp(
        "asciinema",
        ["asciinema", "rec", "--overwrite", "--cols", str(COLS), "--rows", str(ROWS),
         "--command", " ".join(cmd), cast],
    )

import fcntl, struct, termios  # noqa: E402

fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", ROWS, COLS, 0, 0))

buf = b""
last_out = time.time()


def pump(seconds):
    """Read output for up to `seconds`; return True if the child is gone."""
    global buf, last_out
    end = time.time() + seconds
    while time.time() < end:
        r, _, _ = select.select([fd], [], [], 0.1)
        if r:
            try:
                data = os.read(fd, 65536)
            except OSError:
                return True
            if not data:
                return True
            buf += data
            last_out = time.time()
    return False


def wait_quiet(quiet, limit):
    start = time.time()
    while time.time() - start < limit:
        if pump(0.5):
            return True
        if time.time() - last_out > quiet:
            return False
    return False


def type_slowly(text, delay=0.04):
    for ch in text:
        os.write(fd, ch.encode())
        pump(delay)


# Start-up: answer the folder-trust question if it comes ("No, exit" is
# the first choice, so move down to "Yes" first), then wait for the input
# box to settle. The moment it was answered goes to <cast>.trusted, so the
# recording can start after it.
started = time.time()
deadline = started + 30
while time.time() < deadline:
    pump(0.5)
    low = buf.lower()
    if b"trust" in low and b"folder" in low:
        time.sleep(0.5)
        os.write(fd, b"\x1b[B")
        pump(0.4)
        os.write(fd, b"\r")
        with open(cast + ".trusted", "w") as f:
            f.write(str(time.time() - started))
        buf = b""
        break
    if time.time() - last_out > 3 and buf:
        break
wait_quiet(2.5, 20)

type_slowly(prompt)
pump(0.6)
os.write(fd, b"\r")

# Claude Code prints "<verb> for Ns · done 11:53 AM" when the turn ends.
import re  # noqa: E402

buf = b""
finish = time.time() + 300
while time.time() < finish:
    if pump(0.5):
        break
    plain = re.sub(rb"\x1b\[[0-9;?<>=]*[A-Za-z~]", b"", buf)
    if re.search(rb"for \d+s\s*\xc2\xb7\s*done", plain):
        break
pump(2)
# The answer is on screen; the recording ends here (see record.sh).
with open(cast + ".done", "w") as f:
    f.write(str(time.time() - started))
# Close whatever Claude Code put up at the end (a tip, a survey) first.
os.write(fd, b"\x1b")
pump(1)
type_slowly("/exit")
pump(0.4)
os.write(fd, b"\r")
pump(5)
os.waitpid(pid, 0)
