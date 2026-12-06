#!/usr/bin/env bash
# Record the README demo: a real interactive Claude Code session (with
# the vibesurfer skill) answering a question from Hacker News, next to
# vibesurfer's own recording of the headless page it drives.
#
# drive.py runs Claude Code in a pseudo-terminal under asciinema and
# types like a person would: the question, then /exit once Claude is
# done. Each run differs: the model, the front page and the timings are
# live.
#
# Output: docs/demo.mp4 and docs/demo.gif.
#
#   docs/demo/record.sh                      # record a take and render it
#   RENDER=/tmp/vsd.XXXX docs/demo/record.sh # render a recorded take again
#
# Needs claude, asciinema, agg, ffmpeg, sqlite3, python3.

set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
ROOT=$PWD
VS_BIN="$ROOT/target/release/vs"
for t in agg ffmpeg python3; do command -v "$t" >/dev/null || { echo "$t not on PATH" >&2; exit 1; }; done

if [[ -n "${RENDER:-}" ]]; then
  D=$RENDER
else
  [[ -x "$VS_BIN" ]] || { echo "build first: cargo build --release" >&2; exit 1; }
  for t in claude asciinema sqlite3; do command -v "$t" >/dev/null || { echo "$t not on PATH" >&2; exit 1; }; done
  PROMPT=${PROMPT:-"Use vibesurfer: open Hacker News, click into the top story's comments, and tell me what the top comment says."}
  # Short path: the daemon socket must fit AF_UNIX's 104-byte limit.
  D=$(mktemp -d /tmp/vsd.XXXX)
  H="$D/.vibesurfer"
  mkdir -p "$D/bin" "$H" "$D/.claude/skills" "$D/out"
  cp -R skills/vibesurfer "$D/.claude/skills/"
  cat > "$D/bin/vs" <<SHIM
#!/usr/bin/env bash
exec "$VS_BIN" --home "$H" "\$@"
SHIM
  chmod +x "$D/bin/vs"

  "$VS_BIN" --home "$H" serve > "$D/daemon.log" 2>&1 &
  DAEMON=$!
  cleanup() { "$VS_BIN" --home "$H" serve --stop >/dev/null 2>&1 || kill "$DAEMON" 2>/dev/null || true; }
  trap cleanup EXIT
  for _ in $(seq 1 40); do [[ -S "$H/daemon.sock" ]] && break; sleep 0.25; done

  # Record the first page Claude opens, from the moment it exists.
  (
    while :; do
      row=$(sqlite3 "$H/state.db" "select id||' '||session_id from pages order by rowid limit 1" 2>/dev/null || true)
      [[ -n "$row" ]] && break
      sleep 0.1
    done
    read -r page session <<<"$row"
    python3 -c 'import time; print(time.time())' > "$D/out/rec_start"
    "$VS_BIN" --home "$H" record start "$page" -S "$session" --width 1020 >/dev/null
    echo "$page $session" > "$D/out/rec_page"
  ) &
  WATCH=$!

  # Claude Code sees only this folder's settings (the skill) and no MCP
  # servers, and a clean environment: a session started from inside
  # another agent would inherit its markers and modes and say so on screen.
  python3 -c 'import time; print(time.time())' > "$D/out/claude_start"
  python3 docs/demo/drive.py "$D/out/terminal.full.cast" "$PROMPT" -- \
    "cd $D && env -i HOME=$HOME USER=$USER LANG=en_US.UTF-8 TERM=xterm-256color DISABLE_AUTOUPDATER=1 PATH=$D/bin:/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin claude --permission-mode default --allowed-tools Bash --setting-sources project --strict-mcp-config --mcp-config '{\"mcpServers\":{}}'"
  wait "$WATCH" 2>/dev/null || true

  read -r page session < "$D/out/rec_page"
  video=$("$VS_BIN" --home "$H" record stop "$page" -S "$session" | grep -oE '/[^ ]+\.mp4' | head -1)
  cp "$video" "$D/out/page.mp4"
fi

# Keep the part after the folder-trust prompt the driver answered and
# before /exit, and blank Claude Code's account banner (plan usage).
cut=0
[[ -f "$D/out/terminal.full.cast.trusted" ]] && cut=$(echo "$(cat "$D/out/terminal.full.cast.trusted") + 0.3" | bc)
end=$(cat "$D/out/terminal.full.cast.done" 2>/dev/null || echo 100000)
python3 - "$D/out/terminal.full.cast" "$D/out/terminal.cast" "$cut" "$end" <<'PY'
import json, re, sys
# asciinema v2 stamps events with time since start; v3 with time since
# the previous event.
src, dst, cut, end = sys.argv[1], sys.argv[2], float(sys.argv[3]), float(sys.argv[4])
esc = re.compile(r"\x1b\[[0-9;?]*[A-Za-z]")

def blank(seg):
    # Keep escape sequences (cursor moves, colours), blank what they show.
    parts, pos = [], 0
    for m in esc.finditer(seg):
        parts.append(" " * (m.start() - pos))
        parts.append(m.group())
        pos = m.end()
    parts.append(" " * (len(seg) - pos))
    return "".join(parts)

def mask(s):
    # The banner reads "You've used N% of your weekly limit · resets ...",
    # drawn word by word between cursor moves, sometimes from mid-line.
    while "weekly" in s:
        i = s.find("weekly")
        starts = [m.start() for m in re.finditer(r"You've|\d+%", s[max(0, i - 120):i])]
        a = max(0, i - 120) + (starts[0] if starts else 0)
        b = s.find("\x1b[39m", i)
        b = len(s) if b < 0 else b
        s = s[:a] + blank(s[a:b]) + s[b:]
    return s
lines = open(src).read().splitlines()
v3 = json.loads(lines[0]).get("version") == 3
out, t, first = [lines[0]], 0.0, True
for l in lines[1:]:
    if not l.startswith("["):
        continue
    e = json.loads(l)
    t = t + e[0] if v3 else e[0]
    if t < cut:
        continue
    if t >= end:
        break
    e[0] = round(t - cut, 6) if (first or not v3) else e[0]
    first = False
    if isinstance(e[2], str):
        e[2] = mask(e[2])
    out.append(json.dumps(e))
open(dst, "w").write("\n".join(out) + "\n")
PY
agg --theme monokai --font-size 22 --idle-time-limit 1000 "$D/out/terminal.cast" "$D/out/terminal.gif"

# One 16:9 frame (1920x1080) on the terminal's background: the terminal
# on the left at full height (Claude Code's footer rows cropped), the
# page on the right, 1020 px wide and centred. The page recording starts
# when Claude opens the page, so it is padded with an empty panel until
# then and both sides share one clock. Played at 2x.
offset=$(echo "$(cat "$D/out/rec_start") - $(cat "$D/out/claude_start") - $cut" | bc)
ffmpeg -y -loglevel error -i "$D/out/terminal.gif" -i "$D/out/page.mp4" -filter_complex "\
color=c=0x272822:s=1920x1080:r=20[bg];\
[0:v]crop=iw:ih*37/40:0:0,scale=-2:1040,setpts=PTS-STARTPTS,fps=20[t];\
[1:v]crop=iw*0.86:ih:iw*0.07:0,tpad=start_duration=${offset}:color=0x272822,scale=1020:-2,fps=20[p];\
[bg][t]overlay=x=20:y=20:shortest=1[a];\
[a][p]overlay=x=W-w-20:y=(H-h)/2:shortest=1,setpts=PTS/2[v]" \
  -map "[v]" -c:v libx264 -pix_fmt yuv420p -movflags +faststart docs/demo.mp4
ffmpeg -y -loglevel error -i docs/demo.mp4 -vf "fps=10,scale=1280:-1:flags=lanczos,split[a][b];[a]palettegen=max_colors=128[pal];[b][pal]paletteuse=dither=bayer" docs/demo.gif

echo "wrote docs/demo.mp4 and docs/demo.gif ($(du -h docs/demo.gif | cut -f1)); raw files in $D/out"
